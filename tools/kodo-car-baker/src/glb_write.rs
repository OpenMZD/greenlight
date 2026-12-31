// SPDX-License-Identifier: GPL-3.0-or-later
//! Spec-compliant glTF 2.0 `.glb` binary exporter for generating clean-room source vehicle packs.

use crate::glcar_write::{
    BakedMesh, MAT_FEATURE_LINE, MATERIAL_NAMES, VERT_FLAG_FEATURE_EDGE_NEG,
    VERT_FLAG_FEATURE_EDGE_POS,
};
use serde_json::{Map, Value, json};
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
    let mut buffer_views: Vec<Value> = Vec::new();
    let mut accessors: Vec<Value> = Vec::new();
    let mut meshes_json: Vec<Value> = Vec::new();
    let mut nodes_json: Vec<Value> = Vec::new();
    let mut scene_nodes: Vec<usize> = Vec::new();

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

            let mut attrs = Map::new();
            attrs.insert("POSITION".to_owned(), json!(pos_acc));
            attrs.insert("NORMAL".to_owned(), json!(nrm_acc));
            if bucket.has_edge_uv && bucket.texcoords.len() == bucket.positions.len() {
                let uv_acc = push_vec2_buffer(
                    &mut bin,
                    &mut buffer_views,
                    &mut accessors,
                    &bucket.texcoords,
                );
                attrs.insert("TEXCOORD_0".to_owned(), json!(uv_acc));
            }
            prims_json.push(json!({
                "attributes": Value::Object(attrs),
                "indices": idx_acc,
                "material": mat_id,
                "mode": 4
            }));
        }

        let node_name = NODE_NAMES
            .get(usize::from(*wheel_id))
            .copied()
            .unwrap_or("chassis");
        let mesh_idx = meshes_json.len();
        meshes_json.push(json!({ "name": node_name, "primitives": prims_json }));
        let node_idx = nodes_json.len();
        nodes_json.push(json!({ "name": node_name, "mesh": mesh_idx }));
        scene_nodes.push(node_idx);
    }

    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let materials: Vec<Value> = MATERIAL_NAMES
        .iter()
        .map(|&name| json!({ "name": name }))
        .collect();
    let root = json!({
        "asset": { "version": "2.0", "generator": "kodo-car-baker" },
        "scene": 0,
        "scenes": [{ "nodes": scene_nodes }],
        "nodes": nodes_json,
        "meshes": meshes_json,
        "materials": materials,
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": buffer_views,
        "accessors": accessors
    });

    let mut json_bytes = serde_json::to_vec(&root).map_err(|e| format!("glTF JSON encode: {e}"))?;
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

fn push_vec3_buffer(
    bin: &mut Vec<u8>,
    bvs: &mut Vec<Value>,
    accs: &mut Vec<Value>,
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
    bvs.push(json!({
        "buffer": 0,
        "byteOffset": byte_offset,
        "byteLength": byte_length,
        "target": 34_962
    }));

    let acc_idx = accs.len();
    let mut acc = json!({
        "bufferView": bv_idx,
        "componentType": 5126,
        "count": vecs.len(),
        "type": "VEC3"
    });
    if with_bounds
        && !vecs.is_empty()
        && let Some(obj) = acc.as_object_mut()
    {
        obj.insert("min".to_owned(), json!([mn[0], mn[1], mn[2]]));
        obj.insert("max".to_owned(), json!([mx[0], mx[1], mx[2]]));
    }
    accs.push(acc);
    acc_idx
}

fn push_vec2_buffer(
    bin: &mut Vec<u8>,
    bvs: &mut Vec<Value>,
    accs: &mut Vec<Value>,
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
    bvs.push(json!({
        "buffer": 0,
        "byteOffset": byte_offset,
        "byteLength": byte_length,
        "target": 34_962
    }));
    let acc_idx = accs.len();
    accs.push(json!({
        "bufferView": bv_idx,
        "componentType": 5126,
        "count": vecs.len(),
        "type": "VEC2"
    }));
    acc_idx
}

fn push_u16_buffer(
    bin: &mut Vec<u8>,
    bvs: &mut Vec<Value>,
    accs: &mut Vec<Value>,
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
    bvs.push(json!({
        "buffer": 0,
        "byteOffset": byte_offset,
        "byteLength": byte_length,
        "target": 34_963
    }));
    let acc_idx = accs.len();
    accs.push(json!({
        "bufferView": bv_idx,
        "componentType": 5123,
        "count": indices.len(),
        "type": "SCALAR"
    }));
    acc_idx
}
