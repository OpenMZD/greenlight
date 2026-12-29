// SPDX-License-Identifier: GPL-3.0-or-later
//! Spec-compliant glTF 2.0 `.glb` binary reader supporting full node transforms,
//! `byteStride` accessors, `u8`/`u16`/`u32` indices, semantic material names, and wheel tags.

use crate::glcar_write::{
    BakedMesh, MAT_BODY, MAT_FEATURE_LINE, RawVertex, VERT_FLAG_FEATURE_EDGE_NEG,
    VERT_FLAG_FEATURE_EDGE_POS, VERT_FLAG_FEATURE_LINE, detect_wheel_id, map_semantic_material,
};
use crate::json::{JsonValue, parse_json};
use crate::math::{
    MAT4_IDENTITY, mat3_det_from_mat4, mat3_mul_vec, mat3_normal_from_mat4, mat4_mul,
    mat4_transform_point, normalize3, tri_normal, trs_to_mat4,
};

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const GLB_VERSION: u32 = 2;
const CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"

const COMP_U8: u32 = 5121;
const COMP_U16: u32 = 5123;
const COMP_U32: u32 = 5125;
const COMP_F32: u32 = 5126;

#[derive(Debug, Clone)]
pub struct GlbLoadResult {
    pub mesh: BakedMesh,
    pub warnings: Vec<String>,
}

pub fn load_glb_bytes(bytes: &[u8]) -> Result<GlbLoadResult, String> {
    if bytes.len() < 20 {
        return Err("GLB file too small (< 20 bytes)".to_owned());
    }
    let magic = read_u32_le(bytes, 0)?;
    let version = read_u32_le(bytes, 4)?;
    let declared_len = read_u32_le(bytes, 8)? as usize;
    if magic != GLB_MAGIC {
        return Err(format!("invalid GLB magic 0x{magic:08x}"));
    }
    if version != GLB_VERSION {
        return Err(format!("unsupported GLB version {version} (expected 2)"));
    }
    if declared_len > bytes.len() {
        return Err(format!(
            "GLB truncated: declared {declared_len} bytes, got {}",
            bytes.len()
        ));
    }

    let mut pos = 12usize;
    let mut json_slice: Option<&[u8]> = None;
    let mut bin_slice: Option<&[u8]> = None;
    while pos + 8 <= declared_len {
        let chunk_len = read_u32_le(bytes, pos)? as usize;
        let chunk_type = read_u32_le(bytes, pos + 4)?;
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(chunk_len)
            .ok_or_else(|| "GLB chunk length overflow".to_owned())?;
        if data_end > declared_len {
            return Err("GLB chunk exceeds file length".to_owned());
        }
        match chunk_type {
            CHUNK_JSON if json_slice.is_none() => json_slice = Some(&bytes[data_start..data_end]),
            CHUNK_BIN if bin_slice.is_none() => bin_slice = Some(&bytes[data_start..data_end]),
            _ => {}
        }
        pos = data_end;
    }

    let json_bytes = json_slice.ok_or_else(|| "GLB missing JSON chunk".to_owned())?;
    let bin_bytes = bin_slice.unwrap_or(&[]);
    let json_str = std::str::from_utf8(json_bytes)
        .map_err(|_| "GLB JSON chunk is invalid UTF-8".to_owned())?;
    let root = parse_json(json_str.trim_end_matches(['\0', ' ']))?;
    extract_scene(&root, bin_bytes)
}

struct GltfContext<'a> {
    nodes: &'a [JsonValue],
    meshes: &'a [JsonValue],
    materials: &'a [JsonValue],
    accessors: &'a [JsonValue],
    buffer_views: &'a [JsonValue],
    bin: &'a [u8],
}

fn extract_scene(root: &JsonValue, bin: &[u8]) -> Result<GlbLoadResult, String> {
    let nodes = root
        .get("nodes")
        .and_then(JsonValue::as_array)
        .unwrap_or(&[]);
    let meshes = root
        .get("meshes")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "glTF missing 'meshes' array".to_owned())?;
    let materials = root
        .get("materials")
        .and_then(JsonValue::as_array)
        .unwrap_or(&[]);
    let accessors = root
        .get("accessors")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "glTF missing 'accessors' array".to_owned())?;
    let buffer_views = root
        .get("bufferViews")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "glTF missing 'bufferViews' array".to_owned())?;

    let ctx = GltfContext {
        nodes,
        meshes,
        materials,
        accessors,
        buffer_views,
        bin,
    };

    let mut out = BakedMesh::default();
    let mut warnings = Vec::new();
    let roots = resolve_scene_roots(root, nodes);
    if roots.is_empty() {
        for (mi, mesh_val) in meshes.iter().enumerate() {
            let mesh_name = mesh_val
                .get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let wheel_id = detect_wheel_id(mesh_name).unwrap_or(0);
            append_mesh(&ctx, mi, MAT4_IDENTITY, wheel_id, &mut out, &mut warnings)?;
        }
    } else {
        for root_idx in roots {
            visit_node(&ctx, root_idx, MAT4_IDENTITY, 0, 0, &mut out, &mut warnings)?;
        }
    }

    Ok(GlbLoadResult {
        mesh: out,
        warnings,
    })
}

fn resolve_scene_roots(root: &JsonValue, nodes: &[JsonValue]) -> Vec<usize> {
    if let Some(scenes) = root.get("scenes").and_then(JsonValue::as_array) {
        let scene_idx = root.get("scene").and_then(JsonValue::as_usize).unwrap_or(0);
        if let Some(scene) = scenes.get(scene_idx)
            && let Some(arr) = scene.get("nodes").and_then(JsonValue::as_array)
        {
            return arr.iter().filter_map(JsonValue::as_usize).collect();
        }
    }
    if nodes.is_empty() {
        return Vec::new();
    }
    let mut is_child = vec![false; nodes.len()];
    for node in nodes {
        if let Some(children) = node.get("children").and_then(JsonValue::as_array) {
            for ch in children {
                if let Some(ci) = ch.as_usize()
                    && ci < is_child.len()
                {
                    is_child[ci] = true;
                }
            }
        }
    }
    (0..nodes.len()).filter(|&i| !is_child[i]).collect()
}

fn visit_node(
    ctx: &GltfContext<'_>,
    node_idx: usize,
    parent_mat: [f32; 16],
    inherited_wheel: u8,
    depth: usize,
    out: &mut BakedMesh,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    if depth > 64 {
        return Err("glTF node hierarchy cycle or depth > 64".to_owned());
    }
    let node = ctx
        .nodes
        .get(node_idx)
        .ok_or_else(|| format!("glTF node index {node_idx} out of bounds"))?;
    let local_mat = node_local_matrix(node)?;
    let world_mat = mat4_mul(parent_mat, local_mat);
    let node_name = node.get("name").and_then(JsonValue::as_str).unwrap_or("");
    let wheel_id = detect_wheel_id(node_name).unwrap_or(inherited_wheel);

    if let Some(mesh_idx) = node.get("mesh").and_then(JsonValue::as_usize) {
        append_mesh(ctx, mesh_idx, world_mat, wheel_id, out, warnings)?;
    }
    if let Some(children) = node.get("children").and_then(JsonValue::as_array) {
        for ch in children {
            if let Some(ci) = ch.as_usize() {
                visit_node(ctx, ci, world_mat, wheel_id, depth + 1, out, warnings)?;
            }
        }
    }
    Ok(())
}

fn append_mesh(
    ctx: &GltfContext<'_>,
    mesh_idx: usize,
    world_mat: [f32; 16],
    inherited_wheel: u8,
    out: &mut BakedMesh,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let mesh = ctx
        .meshes
        .get(mesh_idx)
        .ok_or_else(|| format!("glTF mesh index {mesh_idx} out of bounds"))?;
    let mesh_name = mesh.get("name").and_then(JsonValue::as_str).unwrap_or("");
    let wheel_id = if inherited_wheel != 0 {
        inherited_wheel
    } else {
        detect_wheel_id(mesh_name).unwrap_or(0)
    };
    let prims = mesh
        .get("primitives")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("glTF mesh {mesh_idx} missing 'primitives'"))?;

    let normal_mat = mat3_normal_from_mat4(world_mat);
    let flip_winding = mat3_det_from_mat4(world_mat) < 0.0;

    for prim in prims {
        let mode = prim.get("mode").and_then(JsonValue::as_u32).unwrap_or(4);
        if mode != 4 {
            warnings.push(format!(
                "skipping non-TRIANGLES primitive (mode={mode}) in mesh '{mesh_name}'"
            ));
            continue;
        }
        let mat_id = resolve_primitive_material(ctx, prim, warnings);
        let attrs = prim
            .get("attributes")
            .ok_or_else(|| "glTF primitive missing 'attributes'".to_owned())?;
        let pos_acc = attrs
            .get("POSITION")
            .and_then(JsonValue::as_usize)
            .ok_or_else(|| "glTF primitive missing POSITION attribute".to_owned())?;
        let positions = read_f32_vec_accessor::<3>(ctx, pos_acc, "VEC3")?;
        let normals = match attrs.get("NORMAL").and_then(JsonValue::as_usize) {
            Some(n_acc) => Some(read_f32_vec_accessor::<3>(ctx, n_acc, "VEC3")?),
            None => None,
        };
        let texcoords = if mat_id == MAT_FEATURE_LINE {
            match attrs.get("TEXCOORD_0").and_then(JsonValue::as_usize) {
                Some(uv_acc) => Some(read_f32_vec_accessor::<2>(ctx, uv_acc, "VEC2")?),
                None => None,
            }
        } else {
            None
        };
        if let Some(ref uvs) = texcoords
            && uvs.len() != positions.len()
        {
            return Err("glTF TEXCOORD_0 count does not match POSITION count".to_owned());
        }
        let indices = match prim.get("indices").and_then(JsonValue::as_usize) {
            Some(i_acc) => read_index_accessor(ctx, i_acc)?,
            None => (0..positions.len() as u32).collect(),
        };
        if !indices.len().is_multiple_of(3) {
            return Err(format!(
                "glTF primitive index count {} not divisible by 3",
                indices.len()
            ));
        }

        let vert_flags = |vi: usize| -> u16 {
            if mat_id != MAT_FEATURE_LINE {
                return 0;
            }
            if let Some(uvs) = texcoords.as_deref() {
                let u = uvs[vi][0];
                if u <= 0.25 {
                    return VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_NEG;
                }
                if u >= 0.75 {
                    return VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_POS;
                }
            }
            VERT_FLAG_FEATURE_LINE
        };
        if let Some(norms) = normals {
            if norms.len() != positions.len() {
                return Err("glTF NORMAL count does not match POSITION count".to_owned());
            }
            let base = out.vertices.len() as u32;
            for (vi, (p, n)) in positions.iter().zip(norms.iter()).enumerate() {
                let wp = mat4_transform_point(world_mat, *p);
                let wn = normalize3(mat3_mul_vec(normal_mat, *n));
                out.vertices.push(RawVertex {
                    pos: wp,
                    norm: wn,
                    mat_id,
                    wheel_id,
                    flags: vert_flags(vi),
                });
            }
            for tri in indices.as_chunks::<3>().0 {
                let (i0, i1, i2) = (tri[0], tri[1], tri[2]);
                if (i0 as usize) >= positions.len()
                    || (i1 as usize) >= positions.len()
                    || (i2 as usize) >= positions.len()
                {
                    return Err("glTF primitive index out of bounds".to_owned());
                }
                if flip_winding {
                    out.indices
                        .extend_from_slice(&[base + i0, base + i2, base + i1]);
                } else {
                    out.indices
                        .extend_from_slice(&[base + i0, base + i1, base + i2]);
                }
            }
        } else {
            // Compute per-triangle flat normals when NORMAL attribute is absent.
            for tri in indices.as_chunks::<3>().0 {
                let (i0, i1, i2) = if flip_winding {
                    (tri[0] as usize, tri[2] as usize, tri[1] as usize)
                } else {
                    (tri[0] as usize, tri[1] as usize, tri[2] as usize)
                };
                if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
                    return Err("glTF primitive index out of bounds".to_owned());
                }
                let p0 = mat4_transform_point(world_mat, positions[i0]);
                let p1 = mat4_transform_point(world_mat, positions[i1]);
                let p2 = mat4_transform_point(world_mat, positions[i2]);
                let n = tri_normal(p0, p1, p2);
                let base = out.vertices.len() as u32;
                for (vi, p) in [(i0, p0), (i1, p1), (i2, p2)] {
                    out.vertices.push(RawVertex {
                        pos: p,
                        norm: n,
                        mat_id,
                        wheel_id,
                        flags: vert_flags(vi),
                    });
                }
                out.indices.extend_from_slice(&[base, base + 1, base + 2]);
            }
        }
    }
    Ok(())
}

fn resolve_primitive_material(
    ctx: &GltfContext<'_>,
    prim: &JsonValue,
    warnings: &mut Vec<String>,
) -> u8 {
    let Some(mat_idx) = prim.get("material").and_then(JsonValue::as_usize) else {
        return MAT_BODY;
    };
    let name = ctx
        .materials
        .get(mat_idx)
        .and_then(|m| m.get("name"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if let Some(id) = map_semantic_material(name) {
        id
    } else {
        warnings.push(format!(
            "unrecognized material '{name}' (index {mat_idx}) mapped to fallback 'body' (0)"
        ));
        MAT_BODY
    }
}

fn read_f32_vec_accessor<const N: usize>(
    ctx: &GltfContext<'_>,
    acc_idx: usize,
    expected_type: &str,
) -> Result<Vec<[f32; N]>, String> {
    let acc = ctx
        .accessors
        .get(acc_idx)
        .ok_or_else(|| format!("accessor {acc_idx} out of bounds"))?;
    if acc.get("sparse").is_some() {
        return Err(format!(
            "unsupported sparse glTF accessor {acc_idx}; export dense buffers"
        ));
    }
    let comp_type = acc
        .get("componentType")
        .and_then(JsonValue::as_u32)
        .ok_or_else(|| "accessor missing componentType".to_owned())?;
    let acc_type = acc
        .get("type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "accessor missing type".to_owned())?;
    if comp_type != COMP_F32 || acc_type != expected_type {
        return Err(format!(
            "expected {expected_type} f32 accessor {acc_idx}, got {acc_type} compType={comp_type}"
        ));
    }
    let count = acc
        .get("count")
        .and_then(JsonValue::as_usize)
        .ok_or_else(|| "accessor missing count".to_owned())?;
    let (base, stride) = accessor_checked_bounds(ctx, acc, count, N * 4)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = base + i * stride;
        let mut v = [0.0f32; N];
        for (k, slot) in v.iter_mut().enumerate() {
            *slot = read_f32_le(ctx.bin, off + k * 4)?;
        }
        out.push(v);
    }
    Ok(out)
}

fn read_index_accessor(ctx: &GltfContext<'_>, acc_idx: usize) -> Result<Vec<u32>, String> {
    let acc = ctx
        .accessors
        .get(acc_idx)
        .ok_or_else(|| format!("index accessor {acc_idx} out of bounds"))?;
    if acc.get("sparse").is_some() {
        return Err(format!(
            "unsupported sparse glTF index accessor {acc_idx}; export dense buffers"
        ));
    }
    let acc_type = acc
        .get("type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "index accessor missing type".to_owned())?;
    if acc_type != "SCALAR" {
        return Err(format!(
            "expected SCALAR index accessor {acc_idx}, got {acc_type}"
        ));
    }
    let comp_type = acc
        .get("componentType")
        .and_then(JsonValue::as_u32)
        .ok_or_else(|| "index accessor missing componentType".to_owned())?;
    let count = acc
        .get("count")
        .and_then(JsonValue::as_usize)
        .ok_or_else(|| "index accessor missing count".to_owned())?;
    let elem_size = match comp_type {
        COMP_U8 => 1usize,
        COMP_U16 => 2usize,
        COMP_U32 => 4usize,
        other => return Err(format!("unsupported index componentType {other}")),
    };
    let (base, stride) = accessor_checked_bounds(ctx, acc, count, elem_size)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = base + i * stride;
        let val = match comp_type {
            COMP_U8 => u32::from(ctx.bin[off]),
            COMP_U16 => u32::from(u16::from_le_bytes([ctx.bin[off], ctx.bin[off + 1]])),
            COMP_U32 => read_u32_le(ctx.bin, off)?,
            _ => unreachable!(),
        };
        out.push(val);
    }
    Ok(out)
}

fn accessor_checked_bounds(
    ctx: &GltfContext<'_>,
    acc: &JsonValue,
    count: usize,
    elem_bytes: usize,
) -> Result<(usize, usize), String> {
    let bv_idx = acc
        .get("bufferView")
        .and_then(JsonValue::as_usize)
        .ok_or_else(|| "accessor missing bufferView".to_owned())?;
    let bv = ctx
        .buffer_views
        .get(bv_idx)
        .ok_or_else(|| format!("bufferView {bv_idx} out of bounds"))?;
    let buffer_idx = bv
        .get("buffer")
        .and_then(JsonValue::as_usize)
        .ok_or_else(|| "bufferView missing buffer index".to_owned())?;
    if buffer_idx != 0 {
        return Err(format!(
            "unsupported external or non-zero glTF buffer {buffer_idx} in .glb"
        ));
    }
    let bv_off = bv
        .get("byteOffset")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0);
    let bv_len = bv
        .get("byteLength")
        .and_then(JsonValue::as_usize)
        .ok_or_else(|| "bufferView missing byteLength".to_owned())?;
    let bv_end = bv_off
        .checked_add(bv_len)
        .ok_or_else(|| "bufferView offset overflow".to_owned())?;
    if bv_end > ctx.bin.len() {
        return Err("bufferView exceeds BIN chunk".to_owned());
    }
    let acc_off = acc
        .get("byteOffset")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0);
    let stride = bv
        .get("byteStride")
        .and_then(JsonValue::as_usize)
        .unwrap_or(elem_bytes);
    if stride < elem_bytes {
        return Err("bufferView byteStride smaller than element size".to_owned());
    }
    let base = bv_off
        .checked_add(acc_off)
        .ok_or_else(|| "accessor byteOffset overflow".to_owned())?;
    if count > 0 {
        let last_off = (count - 1)
            .checked_mul(stride)
            .and_then(|span| base.checked_add(span))
            .and_then(|off| off.checked_add(elem_bytes))
            .ok_or_else(|| "accessor span overflow".to_owned())?;
        if last_off > bv_end {
            return Err("accessor count exceeds bufferView bounds".to_owned());
        }
    } else if base > bv_end {
        return Err("accessor byteOffset exceeds bufferView bounds".to_owned());
    }
    Ok((base, stride))
}

fn node_local_matrix(node: &JsonValue) -> Result<[f32; 16], String> {
    if let Some(arr) = node.get("matrix").and_then(JsonValue::as_array) {
        if arr.len() != 16 {
            return Err("glTF node matrix must have 16 elements".to_owned());
        }
        let mut m = [0.0f32; 16];
        for (dst, src) in m.iter_mut().zip(arr.iter()) {
            *dst = json_finite_f32(src, "node matrix")?;
        }
        return Ok(m);
    }
    let t = read_json_vec(node.get("translation"), [0.0, 0.0, 0.0])?;
    let r = read_json_vec(node.get("rotation"), [0.0, 0.0, 0.0, 1.0])?;
    let s = read_json_vec(node.get("scale"), [1.0, 1.0, 1.0])?;
    Ok(trs_to_mat4(t, r, s))
}

fn json_finite_f32(val: &JsonValue, label: &str) -> Result<f32, String> {
    let raw = val
        .as_f64()
        .ok_or_else(|| format!("non-numeric entry in {label}"))?;
    let f = raw as f32;
    if !f.is_finite() {
        return Err(format!("non-finite f32 entry in {label}"));
    }
    Ok(f)
}

fn read_json_vec<const N: usize>(
    val: Option<&JsonValue>,
    default: [f32; N],
) -> Result<[f32; N], String> {
    let Some(arr) = val.and_then(JsonValue::as_array) else {
        return Ok(default);
    };
    if arr.len() != N {
        return Err(format!("expected {N}-element JSON array"));
    }
    let mut out = [0.0f32; N];
    for (dst, src) in out.iter_mut().zip(arr.iter()) {
        *dst = json_finite_f32(src, "vec")?;
    }
    Ok(out)
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let s = bytes
        .get(off..off + 4)
        .ok_or_else(|| "unexpected EOF reading u32".to_owned())?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_f32_le(bytes: &[u8], off: usize) -> Result<f32, String> {
    let s = bytes
        .get(off..off + 4)
        .ok_or_else(|| "unexpected EOF reading f32".to_owned())?;
    let val = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    if !val.is_finite() {
        return Err("non-finite f32 in GLB binary chunk".to_owned());
    }
    Ok(val)
}
