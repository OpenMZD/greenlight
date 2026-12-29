// SPDX-License-Identifier: GPL-3.0-or-later
//! Winding-consistency, security-hardening, and parser-parity regression tests for `kodo-car-baker`.

use crate::bake_glb_to_glcar;
use crate::creases::append_auto_feature_lines;
use crate::glb_read::load_glb_bytes;
use crate::glb_write::write_glb_bytes;
use crate::glcar_inspect::validate_and_inspect_glcar;
use crate::glcar_write::{
    BakedMesh, GLCAR_HEADER_BYTES, MAT_BODY, MAT_FEATURE_LINE, MAT_GLASS, MAX_GLCAR_FILE_BYTES,
    RawVertex, crc32_ieee, pack_glcar,
};
use crate::json::{JsonValue, parse_json};
use crate::manifest::{VehicleManifest, parse_manifest};
use crate::math::{dot3, face_normal_or_zero, normalize3};
use crate::mazda3_details::build_default_mazda3;
use std::collections::BTreeMap;

fn pack_raw_glb(root: &JsonValue, bin: &[u8]) -> Vec<u8> {
    let mut json_bytes = root.to_json_string().into_bytes();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let mut bin_padded = bin.to_vec();
    while !bin_padded.len().is_multiple_of(4) {
        bin_padded.push(0);
    }
    let total = 12 + 8 + json_bytes.len() + 8 + bin_padded.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin_padded.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin_padded);
    glb
}

fn dequantize_baked_mesh(bytes: &[u8]) -> (Vec<RawVertex>, Vec<u16>) {
    let read_f32 = |off: usize| f32::from_le_bytes(bytes[off..off + 4].try_into().expect("f32"));
    let bmin = [read_f32(116), read_f32(120), read_f32(124)];
    let bmax = [read_f32(128), read_f32(132), read_f32(136)];
    let v_count = u32::from_le_bytes(bytes[296..300].try_into().expect("v")) as usize;
    let i_count = u32::from_le_bytes(bytes[300..304].try_into().expect("i")) as usize;

    let mut verts = Vec::with_capacity(v_count);
    for vi in 0..v_count {
        let base = GLCAR_HEADER_BYTES + vi * 16;
        let qpos = [
            i16::from_le_bytes([bytes[base], bytes[base + 1]]),
            i16::from_le_bytes([bytes[base + 2], bytes[base + 3]]),
            i16::from_le_bytes([bytes[base + 4], bytes[base + 5]]),
        ];
        let qnrm = [
            i16::from_le_bytes([bytes[base + 6], bytes[base + 7]]),
            i16::from_le_bytes([bytes[base + 8], bytes[base + 9]]),
            i16::from_le_bytes([bytes[base + 10], bytes[base + 11]]),
        ];
        let mut pos = [0.0f32; 3];
        for k in 0..3 {
            let u = (f32::from(qpos[k].clamp(-32_767, 32_767)) + 32_767.0) / 65_534.0;
            pos[k] = bmin[k] + u * (bmax[k] - bmin[k]);
        }
        let norm = normalize3([
            f32::from(qnrm[0]) / 32_767.0,
            f32::from(qnrm[1]) / 32_767.0,
            f32::from(qnrm[2]) / 32_767.0,
        ]);
        verts.push(RawVertex {
            pos,
            norm,
            mat_id: bytes[base + 12],
            wheel_id: bytes[base + 13],
            flags: u16::from_le_bytes([bytes[base + 14], bytes[base + 15]]),
        });
    }
    let idx_start = GLCAR_HEADER_BYTES + v_count * 16;
    let indices: Vec<u16> = bytes[idx_start..idx_start + i_count * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    (verts, indices)
}

#[test]
fn mazda3_has_zero_winding_vs_vertex_normal_flips_across_all_parts() {
    let generated = build_default_mazda3();
    let glb = write_glb_bytes(&generated.mesh).expect("write glb");
    let baked = bake_glb_to_glcar(&glb, &generated.manifest_toml).expect("bake");
    validate_and_inspect_glcar(&baked.bytes).expect("strict inspect");

    let (verts, indices) = dequantize_baked_mesh(&baked.bytes);
    let mut flipped_by_mat = [0usize; 13];
    let mut flipped_by_wheel = [0usize; 5];
    let mut flipped_samples = Vec::new();
    for tri in indices.as_chunks::<3>().0 {
        let va = verts[usize::from(tri[0])];
        let vb = verts[usize::from(tri[1])];
        let vc = verts[usize::from(tri[2])];
        let fnrm = face_normal_or_zero(va.pos, vb.pos, vc.pos);
        if fnrm == [0.0, 0.0, 0.0] {
            continue;
        }
        let vavg = normalize3([
            va.norm[0] + vb.norm[0] + vc.norm[0],
            va.norm[1] + vb.norm[1] + vc.norm[1],
            va.norm[2] + vb.norm[2] + vc.norm[2],
        ]);
        if dot3(fnrm, vavg) < -0.05 {
            flipped_by_mat[usize::from(va.mat_id)] += 1;
            flipped_by_wheel[usize::from(va.wheel_id)] += 1;
            if flipped_samples.len() < 8 {
                flipped_samples.push((va.mat_id, va.wheel_id, va.pos, dot3(fnrm, vavg)));
            }
        }
    }
    assert_eq!(
        flipped_by_mat, [0; 13],
        "winding-vs-normal flips by material: {flipped_by_mat:?}, by wheel: {flipped_by_wheel:?}, samples: {flipped_samples:?}"
    );
    assert_eq!(flipped_by_wheel, [0; 5]);
}

#[test]
fn auto_feature_lines_offset_outward_even_if_user_glass_winding_is_inverted() {
    // Glass quad at y = 1.0 with outward vertex normals +Y, but intentionally inverted CW winding.
    let mut mesh = BakedMesh {
        vertices: vec![
            RawVertex {
                pos: [0.0, 1.0, 0.0],
                norm: [0.0, 1.0, 0.0],
                mat_id: MAT_GLASS,
                wheel_id: 0,
                flags: 0,
            },
            RawVertex {
                pos: [0.5, 1.0, 0.0],
                norm: [0.0, 1.0, 0.0],
                mat_id: MAT_GLASS,
                wheel_id: 0,
                flags: 0,
            },
            RawVertex {
                pos: [0.5, 1.0, 0.5],
                norm: [0.0, 1.0, 0.0],
                mat_id: MAT_GLASS,
                wheel_id: 0,
                flags: 0,
            },
            RawVertex {
                pos: [0.0, 1.0, 0.5],
                norm: [0.0, 1.0, 0.0],
                mat_id: MAT_GLASS,
                wheel_id: 0,
                flags: 0,
            },
        ],
        // Inverted winding: cross((0.5,0,0), (0.5,0,0.5)) = (0, -0.25, 0) = -Y!
        indices: vec![0, 1, 2, 0, 2, 3],
    };
    let mut warnings = Vec::new();
    let added = append_auto_feature_lines(&mut mesh, 32.0, 0.008, &mut warnings);
    assert_eq!(added, 4);
    for v in mesh
        .vertices
        .iter()
        .filter(|v| v.mat_id == MAT_FEATURE_LINE)
    {
        assert!(
            v.pos[1] > 1.001,
            "expected +2mm outward Y offset, got {}",
            v.pos[1]
        );
        assert!(
            v.norm[1] > 0.9,
            "expected outward +Y normal, got {:?}",
            v.norm
        );
    }
}

#[test]
fn baker_enforces_512kib_cap_and_strict_inspect_parity() {
    // 1. Over-budget > 512 KiB mesh MUST fail in pack_glcar().
    let mut huge_mesh = BakedMesh::default();
    let n_verts = 33_000u32; // 33000 * 16 = 528,000 B > 512 KiB (524,288 B)
    for i in 0..n_verts {
        let x = (i as f32) * 0.0001;
        huge_mesh.vertices.push(RawVertex {
            pos: [x, 0.5, 0.0],
            norm: [0.0, 1.0, 0.0],
            mat_id: MAT_BODY,
            wheel_id: 0,
            flags: 0,
        });
    }
    huge_mesh.indices.extend_from_slice(&[0, 1, 2]);
    let manifest = VehicleManifest {
        id: "big-car".to_owned(),
        display_name: "Big Car".to_owned(),
        wheel_centers: Some([[0.0; 3]; 4]),
        ..VehicleManifest::default()
    };
    let err = pack_glcar(&huge_mesh, &manifest).expect_err("must reject > 512 KiB");
    assert!(err.contains("512 KiB"), "unexpected error: {err}");

    // 2. Strict inspect MUST reject invalid mat_id, flags, OOB index, and > 512 KiB.
    let generated = build_default_mazda3();
    let glb = write_glb_bytes(&generated.mesh).expect("glb");
    let baked = bake_glb_to_glcar(&glb, &generated.manifest_toml).expect("bake");

    let mut bad_mat = baked.bytes.clone();
    bad_mat[GLCAR_HEADER_BYTES + 12] = 99;
    let crc = crc32_ieee(&bad_mat[16..]);
    bad_mat[12..16].copy_from_slice(&crc.to_le_bytes());
    assert!(validate_and_inspect_glcar(&bad_mat).is_err());

    let mut bad_idx = baked.bytes;
    let last = bad_idx.len() - 2;
    bad_idx[last..last + 2].copy_from_slice(&u16::MAX.to_le_bytes());
    let crc = crc32_ieee(&bad_idx[16..]);
    bad_idx[12..16].copy_from_slice(&crc.to_le_bytes());
    assert!(validate_and_inspect_glcar(&bad_idx).is_err());

    assert!(validate_and_inspect_glcar(&vec![0u8; MAX_GLCAR_FILE_BYTES + 1]).is_err());
}

#[test]
fn glb_reader_rejects_sparse_external_buffer_bad_index_type_oom_and_inf_matrix() {
    let make_base = || -> BTreeMap<String, JsonValue> {
        let mut root = BTreeMap::new();
        root.insert(
            "asset".to_owned(),
            JsonValue::Object(BTreeMap::from([(
                "version".to_owned(),
                JsonValue::String("2.0".to_owned()),
            )])),
        );
        root.insert(
            "nodes".to_owned(),
            JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([(
                "mesh".to_owned(),
                JsonValue::Number(0.0),
            )]))]),
        );
        root.insert(
            "meshes".to_owned(),
            JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([(
                "primitives".to_owned(),
                JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([
                    (
                        "attributes".to_owned(),
                        JsonValue::Object(BTreeMap::from([(
                            "POSITION".to_owned(),
                            JsonValue::Number(0.0),
                        )])),
                    ),
                    ("indices".to_owned(), JsonValue::Number(1.0)),
                ]))]),
            )]))]),
        );
        root.insert(
            "bufferViews".to_owned(),
            JsonValue::Array(vec![
                JsonValue::Object(BTreeMap::from([
                    ("buffer".to_owned(), JsonValue::Number(0.0)),
                    ("byteOffset".to_owned(), JsonValue::Number(0.0)),
                    ("byteLength".to_owned(), JsonValue::Number(36.0)),
                ])),
                JsonValue::Object(BTreeMap::from([
                    ("buffer".to_owned(), JsonValue::Number(0.0)),
                    ("byteOffset".to_owned(), JsonValue::Number(36.0)),
                    ("byteLength".to_owned(), JsonValue::Number(6.0)),
                ])),
            ]),
        );
        root.insert(
            "accessors".to_owned(),
            JsonValue::Array(vec![
                JsonValue::Object(BTreeMap::from([
                    ("bufferView".to_owned(), JsonValue::Number(0.0)),
                    ("componentType".to_owned(), JsonValue::Number(5126.0)),
                    ("count".to_owned(), JsonValue::Number(3.0)),
                    ("type".to_owned(), JsonValue::String("VEC3".to_owned())),
                ])),
                JsonValue::Object(BTreeMap::from([
                    ("bufferView".to_owned(), JsonValue::Number(1.0)),
                    ("componentType".to_owned(), JsonValue::Number(5123.0)),
                    ("count".to_owned(), JsonValue::Number(3.0)),
                    ("type".to_owned(), JsonValue::String("SCALAR".to_owned())),
                ])),
            ]),
        );
        root
    };
    let bin = vec![0u8; 44];

    // 1. Sparse accessor rejected.
    let mut r_sparse = make_base();
    if let Some(JsonValue::Array(accs)) = r_sparse.get_mut("accessors")
        && let JsonValue::Object(a0) = &mut accs[0]
    {
        a0.insert("sparse".to_owned(), JsonValue::Object(BTreeMap::new()));
    }
    assert!(load_glb_bytes(&pack_raw_glb(&JsonValue::Object(r_sparse), &bin)).is_err());

    // 2. Non-zero bufferView.buffer rejected.
    let mut r_buf1 = make_base();
    if let Some(JsonValue::Array(bvs)) = r_buf1.get_mut("bufferViews")
        && let JsonValue::Object(b0) = &mut bvs[0]
    {
        b0.insert("buffer".to_owned(), JsonValue::Number(1.0));
    }
    assert!(load_glb_bytes(&pack_raw_glb(&JsonValue::Object(r_buf1), &bin)).is_err());

    // 3. Non-SCALAR index accessor rejected.
    let mut r_vec_idx = make_base();
    if let Some(JsonValue::Array(accs)) = r_vec_idx.get_mut("accessors")
        && let JsonValue::Object(a1) = &mut accs[1]
    {
        a1.insert("type".to_owned(), JsonValue::String("VEC2".to_owned()));
    }
    assert!(load_glb_bytes(&pack_raw_glb(&JsonValue::Object(r_vec_idx), &bin)).is_err());

    // 4. Huge count exceeding bufferView rejected BEFORE allocation (no OOM).
    let mut r_oom = make_base();
    if let Some(JsonValue::Array(accs)) = r_oom.get_mut("accessors")
        && let JsonValue::Object(a0) = &mut accs[0]
    {
        a0.insert("count".to_owned(), JsonValue::Number(1_000_000_000.0));
    }
    assert!(load_glb_bytes(&pack_raw_glb(&JsonValue::Object(r_oom), &bin)).is_err());

    // 5. Overflowing f64 -> f32 Inf translation rejected.
    let mut r_inf = make_base();
    if let Some(JsonValue::Array(nodes)) = r_inf.get_mut("nodes")
        && let JsonValue::Object(n0) = &mut nodes[0]
    {
        n0.insert(
            "translation".to_owned(),
            JsonValue::Array(vec![
                JsonValue::Number(1e40),
                JsonValue::Number(0.0),
                JsonValue::Number(0.0),
            ]),
        );
    }
    assert!(load_glb_bytes(&pack_raw_glb(&JsonValue::Object(r_inf), &bin)).is_err());
}

#[test]
fn json_surrogate_pairs_and_manifest_strictness_verified() {
    // Valid UTF-16 surrogate pair decodes cleanly (U+1F697 automobile).
    let parsed = parse_json(r#"{"note": "\uD83D\uDE97 ok"}"#).expect("valid surrogate pair");
    assert_eq!(
        parsed.get("note").and_then(JsonValue::as_str),
        Some("\u{1F697} ok")
    );

    // Unpaired high/low surrogates and raw control chars rejected.
    assert!(parse_json(r#"{"bad": "\uD83D"}"#).is_err());
    assert!(parse_json(r#"{"bad": "\uDE97"}"#).is_err());
    assert!(parse_json("{\"bad\": \"line1\nline2\"}").is_err());

    // Manifest control chars in display_name rejected.
    assert!(parse_manifest("id = \"car\"\ndisplay_name = \"Bad\\nName\"\n").is_err());
    assert!(parse_manifest("id = \"car\"\ndisplay_name = \"Bad\\tName\"\n").is_err());

    // Manifest empty CSV segments and stray wheel_centers tokens rejected.
    assert!(
        parse_manifest(
            "id = \"car\"\ndisplay_name = \"Car\"\nengine_bay_anchor = [1.0, , 2.0, 3.0]\n"
        )
        .is_err()
    );
    assert!(
        parse_manifest(
            "id = \"car\"\ndisplay_name = \"Car\"\nwheel_centers = [[0,0,0] garbage [1,0,0], [0,0,1], [1,0,1]]\n"
        )
        .is_err()
    );
}
