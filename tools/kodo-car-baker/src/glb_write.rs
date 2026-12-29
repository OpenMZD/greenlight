// SPDX-License-Identifier: GPL-3.0-or-later
//! Spec-compliant glTF 2.0 `.glb` binary exporter for generating clean-room source vehicle packs.

use crate::glcar_write::{
    BakedMesh, MAT_FEATURE_LINE, MATERIAL_NAMES, VERT_FLAG_FEATURE_EDGE_NEG,
    VERT_FLAG_FEATURE_EDGE_POS,
};
use crate::json::JsonValue;
use std::collections::BTreeMap;

const GLB_MAGIC: u32 = 0x4654_6C67;
const GLB_VERSION: u32 = 2;
const CHUNK_JSON: u32 = 0x4E4F_534A;
const CHUNK_BIN: u32 = 0x004E_4942;

const NODE_NAMES: [&str; 5] = ["chassis", "wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"];

struct PrimBuckets {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    texcoords: Vec<[f32; 2]>,
    has_edge_uv: bool,
    indices: Vec<u16>,
    remap: BTreeMap<u32, u16>,
}

impl PrimBuckets {
    fn new() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            texcoords: Vec::new(),
            has_edge_uv: false,
            indices: Vec::new(),
            remap: BTreeMap::new(),
        }
    }
}

pub fn write_glb_bytes(mesh: &BakedMesh) -> Result<Vec<u8>, String> {
    // Partition triangles cleanly by (wheel_id, mat_id) so the exported .glb has standard
    // named Blender-compatible nodes (chassis, wheel_fl..rr) and named materials (0..=12).
    let mut by_node: BTreeMap<u8, BTreeMap<u8, PrimBuckets>> = BTreeMap::new();
    for tri in mesh.indices.as_chunks::<3>().0 {
        let v0 = mesh
            .vertices
            .get(tri[0] as usize)
            .ok_or_else(|| "mesh index out of range".to_owned())?;
        let bucket = by_node
            .entry(v0.wheel_id)
            .or_default()
            .entry(v0.mat_id)
            .or_insert_with(PrimBuckets::new);
        for &orig_idx in tri {
            let local_idx = match bucket.remap.get(&orig_idx) {
                Some(&idx) => idx,
                None => {
                    let v = mesh
                        .vertices
                        .get(orig_idx as usize)
                        .ok_or_else(|| "mesh index out of range".to_owned())?;
                    if bucket.positions.len() >= usize::from(u16::MAX) {
                        return Err("primitive exceeded u16 vertex capacity".to_owned());
                    }
                    let idx = bucket.positions.len() as u16;
                    bucket.positions.push(v.pos);
                    bucket.normals.push(v.norm);
                    if v.mat_id == MAT_FEATURE_LINE {
                        let u = if (v.flags & VERT_FLAG_FEATURE_EDGE_NEG) != 0 {
                            bucket.has_edge_uv = true;
                            0.0
                        } else if (v.flags & VERT_FLAG_FEATURE_EDGE_POS) != 0 {
                            bucket.has_edge_uv = true;
                            1.0
                        } else {
                            0.5
                        };
                        bucket.texcoords.push([u, 0.0]);
                    }
                    bucket.remap.insert(orig_idx, idx);
                    idx
                }
            };
            bucket.indices.push(local_idx);
        }
    }

    let mut bin: Vec<u8> = Vec::new();
    let mut buffer_views: Vec<JsonValue> = Vec::new();
    let mut accessors: Vec<JsonValue> = Vec::new();
    let mut meshes_json: Vec<JsonValue> = Vec::new();
    let mut nodes_json: Vec<JsonValue> = Vec::new();
    let mut scene_nodes: Vec<JsonValue> = Vec::new();

    for (wheel_id, mats) in &by_node {
        let mut prims_json = Vec::new();
        for (&mat_id, bucket) in mats {
            let pos_acc = push_vec3_buffer(
                &mut bin,
                &mut buffer_views,
                &mut accessors,
                &bucket.positions,
                true,
            );
            let nrm_acc = push_vec3_buffer(
                &mut bin,
                &mut buffer_views,
                &mut accessors,
                &bucket.normals,
                false,
            );
            let idx_acc =
                push_u16_buffer(&mut bin, &mut buffer_views, &mut accessors, &bucket.indices);

            let mut attrs = BTreeMap::new();
            attrs.insert("POSITION".to_owned(), JsonValue::Number(pos_acc as f64));
            attrs.insert("NORMAL".to_owned(), JsonValue::Number(nrm_acc as f64));
            if bucket.has_edge_uv && bucket.texcoords.len() == bucket.positions.len() {
                let uv_acc = push_vec2_buffer(
                    &mut bin,
                    &mut buffer_views,
                    &mut accessors,
                    &bucket.texcoords,
                );
                attrs.insert("TEXCOORD_0".to_owned(), JsonValue::Number(uv_acc as f64));
            }

            let mut prim = BTreeMap::new();
            prim.insert("attributes".to_owned(), JsonValue::Object(attrs));
            prim.insert("indices".to_owned(), JsonValue::Number(idx_acc as f64));
            prim.insert("material".to_owned(), JsonValue::Number(f64::from(mat_id)));
            prim.insert("mode".to_owned(), JsonValue::Number(4.0));
            prims_json.push(JsonValue::Object(prim));
        }

        let node_name = NODE_NAMES
            .get(usize::from(*wheel_id))
            .copied()
            .unwrap_or("chassis");
        let mesh_idx = meshes_json.len();
        let mut mesh_obj = BTreeMap::new();
        mesh_obj.insert("name".to_owned(), JsonValue::String(node_name.to_owned()));
        mesh_obj.insert("primitives".to_owned(), JsonValue::Array(prims_json));
        meshes_json.push(JsonValue::Object(mesh_obj));

        let node_idx = nodes_json.len();
        let mut node_obj = BTreeMap::new();
        node_obj.insert("name".to_owned(), JsonValue::String(node_name.to_owned()));
        node_obj.insert("mesh".to_owned(), JsonValue::Number(mesh_idx as f64));
        nodes_json.push(JsonValue::Object(node_obj));
        scene_nodes.push(JsonValue::Number(node_idx as f64));
    }

    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let root = build_gltf_root(
        bin.len(),
        buffer_views,
        accessors,
        meshes_json,
        nodes_json,
        scene_nodes,
    );
    let mut json_bytes = root.to_json_string().into_bytes();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    glb.extend_from_slice(&GLB_VERSION.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&CHUNK_BIN.to_le_bytes());
    glb.extend_from_slice(&bin);
    Ok(glb)
}

fn build_gltf_root(
    bin_len: usize,
    buffer_views: Vec<JsonValue>,
    accessors: Vec<JsonValue>,
    meshes: Vec<JsonValue>,
    nodes: Vec<JsonValue>,
    scene_nodes: Vec<JsonValue>,
) -> JsonValue {
    let mut asset = BTreeMap::new();
    asset.insert("version".to_owned(), JsonValue::String("2.0".to_owned()));
    asset.insert(
        "generator".to_owned(),
        JsonValue::String("kodo-car-baker".to_owned()),
    );

    let mut buffer = BTreeMap::new();
    buffer.insert("byteLength".to_owned(), JsonValue::Number(bin_len as f64));

    let mut scene = BTreeMap::new();
    scene.insert("nodes".to_owned(), JsonValue::Array(scene_nodes));

    let materials: Vec<JsonValue> = MATERIAL_NAMES
        .iter()
        .map(|&name| {
            let mut m = BTreeMap::new();
            m.insert("name".to_owned(), JsonValue::String(name.to_owned()));
            JsonValue::Object(m)
        })
        .collect();

    let mut root = BTreeMap::new();
    root.insert("asset".to_owned(), JsonValue::Object(asset));
    root.insert("scene".to_owned(), JsonValue::Number(0.0));
    root.insert(
        "scenes".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(scene)]),
    );
    root.insert("nodes".to_owned(), JsonValue::Array(nodes));
    root.insert("meshes".to_owned(), JsonValue::Array(meshes));
    root.insert("materials".to_owned(), JsonValue::Array(materials));
    root.insert(
        "buffers".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(buffer)]),
    );
    root.insert("bufferViews".to_owned(), JsonValue::Array(buffer_views));
    root.insert("accessors".to_owned(), JsonValue::Array(accessors));
    JsonValue::Object(root)
}

fn push_vec3_buffer(
    bin: &mut Vec<u8>,
    bvs: &mut Vec<JsonValue>,
    accs: &mut Vec<JsonValue>,
    vecs: &[[f32; 3]],
    with_bounds: bool,
) -> usize {
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let byte_offset = bin.len();
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    for v in vecs {
        for k in 0..3 {
            mn[k] = mn[k].min(v[k]);
            mx[k] = mx[k].max(v[k]);
            bin.extend_from_slice(&v[k].to_le_bytes());
        }
    }
    let byte_length = bin.len() - byte_offset;
    let bv_idx = bvs.len();
    let mut bv = BTreeMap::new();
    bv.insert("buffer".to_owned(), JsonValue::Number(0.0));
    bv.insert(
        "byteOffset".to_owned(),
        JsonValue::Number(byte_offset as f64),
    );
    bv.insert(
        "byteLength".to_owned(),
        JsonValue::Number(byte_length as f64),
    );
    bv.insert("target".to_owned(), JsonValue::Number(34_962.0)); // ARRAY_BUFFER
    bvs.push(JsonValue::Object(bv));

    let acc_idx = accs.len();
    let mut acc = BTreeMap::new();
    acc.insert("bufferView".to_owned(), JsonValue::Number(bv_idx as f64));
    acc.insert("componentType".to_owned(), JsonValue::Number(5126.0)); // FLOAT
    acc.insert("count".to_owned(), JsonValue::Number(vecs.len() as f64));
    acc.insert("type".to_owned(), JsonValue::String("VEC3".to_owned()));
    if with_bounds && !vecs.is_empty() {
        acc.insert(
            "min".to_owned(),
            JsonValue::Array(
                mn.iter()
                    .map(|&v| JsonValue::Number(f64::from(v)))
                    .collect(),
            ),
        );
        acc.insert(
            "max".to_owned(),
            JsonValue::Array(
                mx.iter()
                    .map(|&v| JsonValue::Number(f64::from(v)))
                    .collect(),
            ),
        );
    }
    accs.push(JsonValue::Object(acc));
    acc_idx
}

fn push_vec2_buffer(
    bin: &mut Vec<u8>,
    bvs: &mut Vec<JsonValue>,
    accs: &mut Vec<JsonValue>,
    vecs: &[[f32; 2]],
) -> usize {
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let byte_offset = bin.len();
    for v in vecs {
        bin.extend_from_slice(&v[0].to_le_bytes());
        bin.extend_from_slice(&v[1].to_le_bytes());
    }
    let byte_length = bin.len() - byte_offset;
    let bv_idx = bvs.len();
    let mut bv = BTreeMap::new();
    bv.insert("buffer".to_owned(), JsonValue::Number(0.0));
    bv.insert(
        "byteOffset".to_owned(),
        JsonValue::Number(byte_offset as f64),
    );
    bv.insert(
        "byteLength".to_owned(),
        JsonValue::Number(byte_length as f64),
    );
    bv.insert("target".to_owned(), JsonValue::Number(34_962.0));
    bvs.push(JsonValue::Object(bv));

    let acc_idx = accs.len();
    let mut acc = BTreeMap::new();
    acc.insert("bufferView".to_owned(), JsonValue::Number(bv_idx as f64));
    acc.insert("componentType".to_owned(), JsonValue::Number(5126.0));
    acc.insert("count".to_owned(), JsonValue::Number(vecs.len() as f64));
    acc.insert("type".to_owned(), JsonValue::String("VEC2".to_owned()));
    accs.push(JsonValue::Object(acc));
    acc_idx
}

fn push_u16_buffer(
    bin: &mut Vec<u8>,
    bvs: &mut Vec<JsonValue>,
    accs: &mut Vec<JsonValue>,
    indices: &[u16],
) -> usize {
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let byte_offset = bin.len();
    for &idx in indices {
        bin.extend_from_slice(&idx.to_le_bytes());
    }
    let byte_length = bin.len() - byte_offset;
    let bv_idx = bvs.len();
    let mut bv = BTreeMap::new();
    bv.insert("buffer".to_owned(), JsonValue::Number(0.0));
    bv.insert(
        "byteOffset".to_owned(),
        JsonValue::Number(byte_offset as f64),
    );
    bv.insert(
        "byteLength".to_owned(),
        JsonValue::Number(byte_length as f64),
    );
    bv.insert("target".to_owned(), JsonValue::Number(34_963.0)); // ELEMENT_ARRAY_BUFFER
    bvs.push(JsonValue::Object(bv));

    let acc_idx = accs.len();
    let mut acc = BTreeMap::new();
    acc.insert("bufferView".to_owned(), JsonValue::Number(bv_idx as f64));
    acc.insert("componentType".to_owned(), JsonValue::Number(5123.0)); // UNSIGNED_SHORT
    acc.insert("count".to_owned(), JsonValue::Number(indices.len() as f64));
    acc.insert("type".to_owned(), JsonValue::String("SCALAR".to_owned()));
    accs.push(JsonValue::Object(acc));
    acc_idx
}
