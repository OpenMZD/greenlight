// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit and round-trip integration tests for `kodo-car-baker`.

use crate::bake_glb_to_glcar;
use crate::glb_read::load_glb_bytes;
use crate::glb_write::write_glb_bytes;
use crate::glcar_write::{
    BakedMesh, GLCAR_HEADER_BYTES, GLCAR_MAGIC, MAT_BODY, MAT_FEATURE_LINE, MAT_GLASS,
    MAT_LAMP_CHMSL, MAT_LAMP_FOG, MAT_LAMP_HEADLIGHT, MAT_LAMP_TAILLIGHT, MAT_METAL_ACCENT,
    RawVertex, VERT_FLAG_FEATURE_EDGE_NEG, VERT_FLAG_FEATURE_EDGE_POS, VERT_FLAG_FEATURE_LINE,
    crc32_ieee,
};
use crate::json::JsonValue;
use crate::mazda3_details::build_default_mazda3;
use std::collections::BTreeMap;

fn push_box(mesh: &mut BakedMesh, center: [f32; 3], half: [f32; 3], mat_id: u8, wheel_id: u8) {
    let [cx, cy, cz] = center;
    let [hx, hy, hz] = half;
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, 1.0],
            [
                [cx - hx, cy - hy, cz + hz],
                [cx + hx, cy - hy, cz + hz],
                [cx + hx, cy + hy, cz + hz],
                [cx - hx, cy + hy, cz + hz],
            ],
        ),
        (
            [0.0, 0.0, -1.0],
            [
                [cx + hx, cy - hy, cz - hz],
                [cx - hx, cy - hy, cz - hz],
                [cx - hx, cy + hy, cz - hz],
                [cx + hx, cy + hy, cz - hz],
            ],
        ),
        (
            [1.0, 0.0, 0.0],
            [
                [cx + hx, cy - hy, cz + hz],
                [cx + hx, cy - hy, cz - hz],
                [cx + hx, cy + hy, cz - hz],
                [cx + hx, cy + hy, cz + hz],
            ],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [cx - hx, cy - hy, cz - hz],
                [cx - hx, cy - hy, cz + hz],
                [cx - hx, cy + hy, cz + hz],
                [cx - hx, cy + hy, cz - hz],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [
                [cx - hx, cy + hy, cz + hz],
                [cx + hx, cy + hy, cz + hz],
                [cx + hx, cy + hy, cz - hz],
                [cx - hx, cy + hy, cz - hz],
            ],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [cx - hx, cy - hy, cz - hz],
                [cx + hx, cy - hy, cz - hz],
                [cx + hx, cy - hy, cz + hz],
                [cx - hx, cy - hy, cz + hz],
            ],
        ),
    ];
    for (norm, corners) in faces {
        let base = mesh.vertices.len() as u32;
        for pos in corners {
            mesh.vertices.push(RawVertex {
                pos,
                norm,
                mat_id,
                wheel_id,
                flags: 0,
            });
        }
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

#[test]
fn synthetic_glb_bakes_with_auto_centroids_and_auto_feature_lines() {
    let mut mesh = BakedMesh::default();
    push_box(&mut mesh, [0.0, 0.70, 0.0], [0.85, 0.45, 2.00], MAT_BODY, 0);
    push_box(
        &mut mesh,
        [0.0, 1.25, 0.15],
        [0.62, 0.12, 0.55],
        MAT_GLASS,
        0,
    );
    // 4 wheels at canonical corners
    push_box(
        &mut mesh,
        [-0.75, 0.30, 1.25],
        [0.10, 0.30, 0.30],
        MAT_METAL_ACCENT,
        1,
    );
    push_box(
        &mut mesh,
        [0.75, 0.30, 1.25],
        [0.10, 0.30, 0.30],
        MAT_METAL_ACCENT,
        2,
    );
    push_box(
        &mut mesh,
        [-0.75, 0.30, -1.35],
        [0.10, 0.30, 0.30],
        MAT_METAL_ACCENT,
        3,
    );
    push_box(
        &mut mesh,
        [0.75, 0.30, -1.35],
        [0.10, 0.30, 0.30],
        MAT_METAL_ACCENT,
        4,
    );
    // All 7 lamp groups so auto-centroid resolves 0x7F
    push_box(
        &mut mesh,
        [-0.60, 0.65, 2.02],
        [0.05, 0.05, 0.02],
        MAT_LAMP_HEADLIGHT,
        0,
    );
    push_box(
        &mut mesh,
        [0.60, 0.65, 2.02],
        [0.05, 0.05, 0.02],
        MAT_LAMP_HEADLIGHT,
        0,
    );
    push_box(
        &mut mesh,
        [-0.60, 0.85, -2.02],
        [0.05, 0.05, 0.02],
        MAT_LAMP_TAILLIGHT,
        0,
    );
    push_box(
        &mut mesh,
        [0.60, 0.85, -2.02],
        [0.05, 0.05, 0.02],
        MAT_LAMP_TAILLIGHT,
        0,
    );
    push_box(
        &mut mesh,
        [-0.55, 0.32, 2.02],
        [0.04, 0.04, 0.02],
        MAT_LAMP_FOG,
        0,
    );
    push_box(
        &mut mesh,
        [0.55, 0.32, 2.02],
        [0.04, 0.04, 0.02],
        MAT_LAMP_FOG,
        0,
    );
    push_box(
        &mut mesh,
        [0.0, 1.32, -1.80],
        [0.18, 0.02, 0.02],
        MAT_LAMP_CHMSL,
        0,
    );

    let glb = write_glb_bytes(&mesh).expect("write glb");
    let manifest = "id = \"test-car\"\ndisplay_name = \"Test Car\"\nscale_fit = 1.0\nextract_creases = true\ncrease_angle_deg = 32.0\n";
    let baked = bake_glb_to_glcar(&glb, manifest).expect("bake glcar");

    assert_eq!(&baked.bytes[0..8], &GLCAR_MAGIC);
    let stored_crc = u32::from_le_bytes(baked.bytes[12..16].try_into().expect("crc slice"));
    assert_eq!(stored_crc, crc32_ieee(&baked.bytes[16..]));
    assert_eq!(baked.lamp_bloom_valid_mask, 0x7F);
    assert!((baked.wheel_centers[0][0] - (-0.75)).abs() < 1e-4);
    assert!((baked.wheel_centers[3][2] - (-1.35)).abs() < 1e-4);

    // Verify sharp box creases & glass boundaries emitted feature_line vertices with balanced edge-AA flags.
    let mut feature_verts = 0usize;
    let mut neg_edge_verts = 0usize;
    let mut pos_edge_verts = 0usize;
    for vi in 0..baked.vertex_count {
        let base = GLCAR_HEADER_BYTES + vi * 16;
        let mat_id = baked.bytes[base + 12];
        let flags = u16::from_le_bytes([baked.bytes[base + 14], baked.bytes[base + 15]]);
        if mat_id == MAT_FEATURE_LINE {
            assert!(
                flags == (VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_NEG)
                    || flags == (VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_POS),
                "unexpected feature_line flags 0x{flags:04x}"
            );
            if (flags & VERT_FLAG_FEATURE_EDGE_NEG) != 0 {
                neg_edge_verts += 1;
            } else {
                pos_edge_verts += 1;
            }
            feature_verts += 1;
        }
    }
    assert!(
        feature_verts >= 24 && neg_edge_verts >= 12 && pos_edge_verts >= 12,
        "expected balanced feathered feature-line ribbons, got total={feature_verts} neg={neg_edge_verts} pos={pos_edge_verts}"
    );
}

#[test]
fn glb_node_trs_transform_and_blender_material_suffix_work() {
    // Build a minimal GLB where node translates (+0.5, +1.0, +2.0) and material is "glass.001".
    let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let mut bin = Vec::new();
    for p in positions {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }

    let mut root = BTreeMap::new();
    root.insert(
        "asset".to_owned(),
        JsonValue::Object(BTreeMap::from([(
            "version".to_owned(),
            JsonValue::String("2.0".to_owned()),
        )])),
    );
    root.insert("scene".to_owned(), JsonValue::Number(0.0));
    root.insert(
        "scenes".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([(
            "nodes".to_owned(),
            JsonValue::Array(vec![JsonValue::Number(0.0)]),
        )]))]),
    );
    root.insert(
        "nodes".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([
            (
                "name".to_owned(),
                JsonValue::String("wheel_fr.001".to_owned()),
            ),
            ("mesh".to_owned(), JsonValue::Number(0.0)),
            (
                "translation".to_owned(),
                JsonValue::Array(vec![
                    JsonValue::Number(0.5),
                    JsonValue::Number(1.0),
                    JsonValue::Number(2.0),
                ]),
            ),
        ]))]),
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
                ("material".to_owned(), JsonValue::Number(0.0)),
            ]))]),
        )]))]),
    );
    root.insert(
        "materials".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([(
            "name".to_owned(),
            JsonValue::String("glass.001".to_owned()),
        )]))]),
    );
    root.insert(
        "buffers".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([(
            "byteLength".to_owned(),
            JsonValue::Number(bin.len() as f64),
        )]))]),
    );
    root.insert(
        "bufferViews".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([
            ("buffer".to_owned(), JsonValue::Number(0.0)),
            ("byteOffset".to_owned(), JsonValue::Number(0.0)),
            ("byteLength".to_owned(), JsonValue::Number(bin.len() as f64)),
        ]))]),
    );
    root.insert(
        "accessors".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(BTreeMap::from([
            ("bufferView".to_owned(), JsonValue::Number(0.0)),
            ("componentType".to_owned(), JsonValue::Number(5126.0)),
            ("count".to_owned(), JsonValue::Number(3.0)),
            ("type".to_owned(), JsonValue::String("VEC3".to_owned())),
        ]))]),
    );

    let mut json_bytes = JsonValue::Object(root).to_json_string().into_bytes();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);

    let loaded = load_glb_bytes(&glb).expect("load synthetic glb");
    assert_eq!(loaded.mesh.vertices.len(), 3);
    assert_eq!(loaded.mesh.vertices[0].mat_id, MAT_GLASS);
    assert_eq!(loaded.mesh.vertices[0].wheel_id, 2);
    assert!((loaded.mesh.vertices[0].pos[0] - 0.5).abs() < 1e-5);
    assert!((loaded.mesh.vertices[0].pos[1] - 1.0).abs() < 1e-5);
    assert!((loaded.mesh.vertices[0].pos[2] - 2.0).abs() < 1e-5);
}

#[test]
fn default_mazda3_roundtrip_is_deterministic_and_within_gc2000_budgets() {
    let generated = build_default_mazda3();
    let glb = write_glb_bytes(&generated.mesh).expect("write default glb");
    let run1 = bake_glb_to_glcar(&glb, &generated.manifest_toml).expect("bake run 1");
    let run2 = bake_glb_to_glcar(&glb, &generated.manifest_toml).expect("bake run 2");

    assert_eq!(
        run1.bytes, run2.bytes,
        "baked .glcar must be bit-exact deterministic"
    );
    assert!(
        run1.bytes.len() <= 150 * 1024,
        "baked mazda3 .glcar {} bytes exceeds 150 KiB budget",
        run1.bytes.len()
    );
    assert!(
        run1.tri_count <= 12_000,
        "baked mazda3 tri count {} exceeds 12,000 GC2000 budget",
        run1.tri_count
    );
    assert_eq!(run1.lamp_bloom_valid_mask, 0x7F);

    // Every semantic material 0..=12 and wheel slot 0..=4 must be populated.
    let mut seen_mats = [false; 13];
    let mut seen_wheels = [false; 5];
    for vi in 0..run1.vertex_count {
        let base = GLCAR_HEADER_BYTES + vi * 16;
        seen_mats[usize::from(run1.bytes[base + 12])] = true;
        seen_wheels[usize::from(run1.bytes[base + 13])] = true;
    }
    assert!(
        seen_mats.iter().all(|&s| s),
        "missing semantic materials: {seen_mats:?}"
    );
    assert!(
        seen_wheels.iter().all(|&s| s),
        "missing wheel slots: {seen_wheels:?}"
    );
}
