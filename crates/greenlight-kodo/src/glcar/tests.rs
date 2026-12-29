// SPDX-License-Identifier: GPL-3.0-or-later
//! Exhaustive parser, dequantization, and safe file-loading tests for `glcar`.

use super::parser::crc32_ieee;
use super::{
    BUNDLED_DEFAULT_GLCAR_BYTES, GLCAR_HEADER_BYTES, GLCAR_MAX_MAT_ID, GLCAR_MAX_TRIS,
    GLCAR_MAX_VERTICES, GLCAR_MAX_WHEEL_ID, GlCarError, LAMP_ANCHOR_CHMSL, LAMP_ANCHOR_FRONT_L,
    LAMP_MASK_VALID_BITS, MAT_FEATURE_LINE, MAX_GLCAR_FILE_BYTES, VERT_FLAG_FEATURE_EDGE_NEG,
    VERT_FLAG_FEATURE_EDGE_POS, VERT_FLAG_FEATURE_LINE, bundled_default_glcar,
    discover_user_glcar_packs, list_available_glcar_packs, load_glcar_from_bytes,
    load_glcar_from_file,
};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn reseal_crc(buf: &mut [u8]) {
    let crc = crc32_ieee(&buf[16..]);
    buf[12..16].copy_from_slice(&crc.to_le_bytes());
}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("glcar-test-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn bundled_default_mazda3_parses_cleanly_within_gc2000_budgets() {
    assert!(
        BUNDLED_DEFAULT_GLCAR_BYTES.len() <= 150 * 1024,
        "bundled pack {} bytes exceeds 150 KiB",
        BUNDLED_DEFAULT_GLCAR_BYTES.len()
    );
    let mesh = bundled_default_glcar().expect("bundled mazda3 must parse");
    assert_eq!(mesh.header.id, "mazda3-bm-hatch");
    assert_eq!(mesh.header.display_name, "Mazda3 Hatchback (2014-2018)");
    assert!((mesh.header.scale_fit - 1.0).abs() < 1e-6);
    assert!(mesh.vertices.len() <= GLCAR_MAX_VERTICES);
    assert!(mesh.tri_count() <= 12_000);
    assert!(mesh.tri_count() <= GLCAR_MAX_TRIS);
    assert_eq!(mesh.header.lamp_bloom_valid_mask, LAMP_MASK_VALID_BITS);
    assert!(mesh.header.lamp_anchor(LAMP_ANCHOR_FRONT_L).is_some());
    assert!(mesh.header.lamp_anchor(LAMP_ANCHOR_CHMSL).is_some());
    assert!(mesh.header.lamp_anchor(7).is_none());

    // Canonical ground plane y ~= 0, length ~4.4 m, width ~1.8-2.0 m.
    assert!(mesh.header.bbox_min[1].abs() < 0.02);
    let len_z = mesh.header.bbox_max[2] - mesh.header.bbox_min[2];
    assert!((4.2..=4.6).contains(&len_z), "unexpected Z length {len_z}");

    // Every semantic material 0..=12 and wheel slot 0..=4 must be present.
    let mut seen_mats = [false; 13];
    let mut seen_wheels = [false; 5];
    for v in &mesh.vertices {
        seen_mats[usize::from(v.mat_id)] = true;
        seen_wheels[usize::from(v.wheel_id)] = true;
        let n_len = (v.norm[0] * v.norm[0] + v.norm[1] * v.norm[1] + v.norm[2] * v.norm[2]).sqrt();
        assert!((n_len - 1.0).abs() < 1e-3, "non-unit normal len={n_len}");
    }
    assert!(
        seen_mats.iter().all(|&b| b),
        "missing materials: {seen_mats:?}"
    );
    assert!(
        seen_wheels.iter().all(|&b| b),
        "missing wheel ids: {seen_wheels:?}"
    );

    let vbo = mesh.unpack_interleaved_vbo();
    assert_eq!(vbo.len(), mesh.vertices.len() * 8);
    assert!(vbo.iter().all(|f| f.is_finite()));
    let mut neg_edges = 0usize;
    let mut pos_edges = 0usize;
    for (vi, v) in mesh.vertices.iter().enumerate() {
        let a_wheel = vbo[vi * 8 + 7];
        if v.mat_id == MAT_FEATURE_LINE {
            assert!(
                a_wheel <= 0.5,
                "feature_line a_wheel={a_wheel} must stay <= 0.5 so wheel rotation never fires"
            );
            if (a_wheel - (-0.5)).abs() < 1e-6 {
                neg_edges += 1;
            } else if (a_wheel - 0.5).abs() < 1e-6 {
                pos_edges += 1;
            }
        }
    }
    assert!(
        neg_edges > 0 && pos_edges > 0,
        "bundled pack must unpack balanced -0.5/+0.5 feature-line edge tags (neg={neg_edges}, pos={pos_edges})"
    );
}

#[test]
fn feature_line_vbo_unpacking_is_backward_compatible_with_legacy_packs() {
    let mut mesh = bundled_default_glcar().expect("parse");
    let fi = mesh
        .vertices
        .iter()
        .position(|v| v.mat_id == MAT_FEATURE_LINE)
        .expect("feature line vertex");
    mesh.vertices[fi].flags = VERT_FLAG_FEATURE_LINE;
    assert_eq!(mesh.unpack_interleaved_vbo()[fi * 8 + 7], 0.0);
    mesh.vertices[fi].flags = VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_NEG;
    assert_eq!(mesh.unpack_interleaved_vbo()[fi * 8 + 7], -0.5);
    mesh.vertices[fi].flags = VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_POS;
    assert_eq!(mesh.unpack_interleaved_vbo()[fi * 8 + 7], 0.5);
}

#[test]
fn rejects_corrupt_crc_magic_version_and_length_mismatches() {
    let base = BUNDLED_DEFAULT_GLCAR_BYTES.to_vec();

    // Single bit flip in payload triggers CRC mismatch.
    let mut flipped = base.clone();
    let mid = flipped.len() / 2;
    flipped[mid] ^= 0x01;
    assert!(matches!(
        load_glcar_from_bytes(&flipped),
        Err(GlCarError::CrcMismatch { .. })
    ));

    // Bad magic.
    let mut bad_magic = base.clone();
    bad_magic[0] = b'X';
    assert_eq!(
        load_glcar_from_bytes(&bad_magic),
        Err(GlCarError::InvalidMagic)
    );

    // Bad version.
    let mut bad_ver = base.clone();
    bad_ver[8..12].copy_from_slice(&2u32.to_le_bytes());
    assert_eq!(
        load_glcar_from_bytes(&bad_ver),
        Err(GlCarError::UnsupportedVersion(2))
    );

    // Truncated header.
    assert!(matches!(
        load_glcar_from_bytes(&base[..100]),
        Err(GlCarError::Truncated { .. })
    ));

    // Truncated payload (re-sealed CRC so length check itself triggers).
    let mut trunc = base[..base.len() - 4].to_vec();
    reseal_crc(&mut trunc);
    assert!(matches!(
        load_glcar_from_bytes(&trunc),
        Err(GlCarError::Truncated { .. })
    ));

    // Trailing bytes (re-sealed CRC).
    let mut trailing = base.clone();
    trailing.extend_from_slice(&[0u8; 4]);
    reseal_crc(&mut trailing);
    assert!(matches!(
        load_glcar_from_bytes(&trailing),
        Err(GlCarError::TrailingBytes { .. })
    ));

    // Oversized buffer (> 512 KiB).
    let huge = vec![0u8; MAX_GLCAR_FILE_BYTES + 1];
    assert!(matches!(
        load_glcar_from_bytes(&huge),
        Err(GlCarError::FileTooLarge { .. })
    ));
}

#[test]
fn rejects_invalid_counts_header_fields_and_vertex_or_index_bounds() {
    let base = BUNDLED_DEFAULT_GLCAR_BYTES.to_vec();

    // Non-finite scale_fit.
    let mut nan_scale = base.clone();
    nan_scale[112..116].copy_from_slice(&f32::NAN.to_le_bytes());
    reseal_crc(&mut nan_scale);
    assert_eq!(
        load_glcar_from_bytes(&nan_scale),
        Err(GlCarError::InvalidHeaderValue("scale_fit"))
    );

    // Inverted bbox_max < bbox_min.
    let mut bad_bbox = base.clone();
    bad_bbox[116..120].copy_from_slice(&5.0f32.to_le_bytes());
    bad_bbox[128..132].copy_from_slice(&1.0f32.to_le_bytes());
    reseal_crc(&mut bad_bbox);
    assert_eq!(
        load_glcar_from_bytes(&bad_bbox),
        Err(GlCarError::InvalidHeaderValue("bbox"))
    );

    // Upper lamp mask bit set.
    let mut bad_mask = base.clone();
    bad_mask[284..288].copy_from_slice(&0x80u32.to_le_bytes());
    reseal_crc(&mut bad_mask);
    assert_eq!(
        load_glcar_from_bytes(&bad_mask),
        Err(GlCarError::InvalidHeaderValue("lamp_bloom_valid_mask"))
    );

    // Invalid UTF-8 in display_name.
    let mut bad_utf8 = base.clone();
    bad_utf8[48] = 0xFF;
    reseal_crc(&mut bad_utf8);
    assert_eq!(
        load_glcar_from_bytes(&bad_utf8),
        Err(GlCarError::InvalidHeaderString("display_name"))
    );

    // Uppercase char in model_id.
    let mut bad_id = base.clone();
    bad_id[16] = b'M';
    reseal_crc(&mut bad_id);
    assert_eq!(
        load_glcar_from_bytes(&bad_id),
        Err(GlCarError::InvalidHeaderString("id"))
    );

    // Vertex count > 65,535.
    let mut too_many_verts = base.clone();
    too_many_verts[296..300].copy_from_slice(&65_536u32.to_le_bytes());
    reseal_crc(&mut too_many_verts);
    assert!(matches!(
        load_glcar_from_bytes(&too_many_verts),
        Err(GlCarError::InvalidCounts { .. })
    ));

    // Triangle count > 16,384 (indices = 49,155).
    let mut too_many_tris = base.clone();
    too_many_tris[300..304].copy_from_slice(&49_155u32.to_le_bytes());
    reseal_crc(&mut too_many_tris);
    assert!(matches!(
        load_glcar_from_bytes(&too_many_tris),
        Err(GlCarError::InvalidCounts { .. })
    ));

    // Index count not multiple of 3.
    let mut bad_mod3 = base.clone();
    bad_mod3[300..304].copy_from_slice(&4u32.to_le_bytes());
    reseal_crc(&mut bad_mod3);
    assert!(matches!(
        load_glcar_from_bytes(&bad_mod3),
        Err(GlCarError::InvalidCounts { .. })
    ));

    // Invalid mat_id > 12.
    let mut bad_mat = base.clone();
    bad_mat[GLCAR_HEADER_BYTES + 12] = GLCAR_MAX_MAT_ID + 1;
    reseal_crc(&mut bad_mat);
    assert!(matches!(
        load_glcar_from_bytes(&bad_mat),
        Err(GlCarError::InvalidVertexAttribute {
            field: "mat_id",
            ..
        })
    ));

    // Invalid wheel_id > 4.
    let mut bad_wheel = base.clone();
    bad_wheel[GLCAR_HEADER_BYTES + 13] = GLCAR_MAX_WHEEL_ID + 1;
    reseal_crc(&mut bad_wheel);
    assert!(matches!(
        load_glcar_from_bytes(&bad_wheel),
        Err(GlCarError::InvalidVertexAttribute {
            field: "wheel_id",
            ..
        })
    ));

    // Invalid vertex flag combinations: unknown bit (0x0008), edge bit without feature bit (0x0002),
    // and both NEG+POS edge bits set simultaneously (0x0007).
    for bad in [0x0008u16, 0x0002u16, 0x0007u16] {
        let mut bad_flags = base.clone();
        bad_flags[GLCAR_HEADER_BYTES + 14..GLCAR_HEADER_BYTES + 16]
            .copy_from_slice(&bad.to_le_bytes());
        reseal_crc(&mut bad_flags);
        assert!(matches!(
            load_glcar_from_bytes(&bad_flags),
            Err(GlCarError::InvalidVertexAttribute { field: "flags", .. })
        ));
    }

    // Out-of-bounds triangle index.
    let mut oob_idx = base;
    let last_idx_off = oob_idx.len() - 2;
    oob_idx[last_idx_off..last_idx_off + 2].copy_from_slice(&u16::MAX.to_le_bytes());
    reseal_crc(&mut oob_idx);
    assert!(matches!(
        load_glcar_from_bytes(&oob_idx),
        Err(GlCarError::IndexOutOfBounds { .. })
    ));
}

#[test]
fn dequantization_precision_is_sub_millimeter() {
    let mesh = bundled_default_glcar().expect("parse");
    // Step size on a 4.42 m car is 4.42 / 65534 ~= 0.067 mm (< 0.2 mm).
    let max_span = (0..3)
        .map(|k| mesh.header.bbox_max[k] - mesh.header.bbox_min[k])
        .fold(0.0f32, f32::max);
    let max_quant_err_m = 0.5 * (max_span / 65_534.0);
    assert!(
        max_quant_err_m < 0.0002,
        "quantization error {max_quant_err_m} m exceeds 0.2 mm"
    );
}

#[test]
fn file_loader_and_discovery_skip_corrupt_oversized_and_symlink_packs() {
    let dir = fresh_temp_dir("discover");

    // 1. Valid custom pack with distinct id.
    let mut custom = BUNDLED_DEFAULT_GLCAR_BYTES.to_vec();
    custom[16..48].fill(0);
    custom[16..24].copy_from_slice(b"mx5-nd-1");
    custom[48..112].fill(0);
    custom[48..59].copy_from_slice(b"MX-5 Miata ");
    reseal_crc(&mut custom);
    let valid_path = dir.join("mx5-nd.glcar");
    fs::write(&valid_path, &custom).expect("write valid");

    // 2. Corrupt pack.
    fs::write(dir.join("broken.glcar"), b"not a valid glcar").expect("write broken");

    // 3. Oversized pack.
    fs::write(dir.join("huge.glcar"), vec![0u8; MAX_GLCAR_FILE_BYTES + 16]).expect("write huge");

    // 4. Non-.glcar file ignored.
    fs::write(dir.join("readme.txt"), b"hello").expect("write txt");

    // 5. Symlink to valid pack MUST be rejected on Unix.
    #[cfg(unix)]
    {
        let link_path = dir.join("symlinked.glcar");
        std::os::unix::fs::symlink(&valid_path, &link_path).expect("create symlink");
        assert_eq!(
            load_glcar_from_file(&link_path),
            Err(GlCarError::UnsafeFilePath)
        );

        // 6. Named pipe (FIFO) MUST fail immediately via O_NONBLOCK without hanging.
        let fifo_path = dir.join("trap.glcar");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo");
        assert!(status.success(), "mkfifo failed");
        assert_eq!(
            load_glcar_from_file(&fifo_path),
            Err(GlCarError::UnsafeFilePath)
        );
    }

    let loaded = load_glcar_from_file(&valid_path).expect("load valid file");
    assert_eq!(loaded.header.id, "mx5-nd-1");

    let discovered = discover_user_glcar_packs(&dir);
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].id, "mx5-nd-1");
    assert_eq!(discovered[0].path.as_deref(), Some(valid_path.as_path()));

    let all = list_available_glcar_packs(Some(&dir));
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "mazda3-bm-hatch");
    assert_eq!(all[0].path, None);
    assert_eq!(all[1].id, "mx5-nd-1");

    // Missing directory fails gracefully with empty list.
    assert!(discover_user_glcar_packs(&dir.join("nonexistent")).is_empty());

    let _ = fs::remove_dir_all(&dir);
}
