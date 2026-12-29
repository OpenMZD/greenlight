// SPDX-License-Identifier: GPL-3.0-or-later
//! Canonical `GLCAR1` compact binary pack serializer, CRC32 checksum, and anchor solver.

use crate::manifest::VehicleManifest;

pub const GLCAR_MAGIC: [u8; 8] = *b"GLCAR1\0\0";
pub const GLCAR_VERSION: u32 = 1;
pub const GLCAR_HEADER_BYTES: usize = 304;
pub const GLCAR_MAX_VERTICES: usize = 65_535;
pub const GLCAR_WARN_TRIS: usize = 12_000;
pub const GLCAR_MAX_TRIS: usize = 16_384;
pub const MAX_GLCAR_FILE_BYTES: usize = 512 * 1024;
pub const GLCAR_MAX_MAT_ID: u8 = 12;
pub const GLCAR_MAX_WHEEL_ID: u8 = 4;
pub const VERT_FLAG_FEATURE_LINE: u16 = 1 << 0;
pub const VERT_FLAG_FEATURE_EDGE_NEG: u16 = 1 << 1;
pub const VERT_FLAG_FEATURE_EDGE_POS: u16 = 1 << 2;
pub const VERT_FLAG_VALID_MASK: u16 =
    VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_NEG | VERT_FLAG_FEATURE_EDGE_POS;

pub const fn is_valid_vertex_flags(flags: u16) -> bool {
    if (flags & !VERT_FLAG_VALID_MASK) != 0 {
        return false;
    }
    let edge_bits = flags & (VERT_FLAG_FEATURE_EDGE_NEG | VERT_FLAG_FEATURE_EDGE_POS);
    if edge_bits != 0 {
        if (flags & VERT_FLAG_FEATURE_LINE) == 0 {
            return false;
        }
        if edge_bits == (VERT_FLAG_FEATURE_EDGE_NEG | VERT_FLAG_FEATURE_EDGE_POS) {
            return false;
        }
    }
    true
}

pub const MAT_BODY: u8 = 0;
pub const MAT_GLASS: u8 = 1;
pub const MAT_TRIM_DARK: u8 = 2;
pub const MAT_METAL_ACCENT: u8 = 3;
pub const MAT_LAMP_HEADLIGHT: u8 = 4;
pub const MAT_LAMP_TAILLIGHT: u8 = 5;
pub const MAT_LAMP_CHMSL: u8 = 6;
pub const MAT_LAMP_FOG: u8 = 7;
pub const MAT_LAMP_TAIL_HOUSING: u8 = 8;
pub const MAT_LAMP_REVERSE: u8 = 9;
pub const MAT_LAMP_HEAD_LENS: u8 = 10;
pub const MAT_LAMP_AMBER_MARKER: u8 = 11;
pub const MAT_FEATURE_LINE: u8 = 12;

pub const MATERIAL_NAMES: [&str; 13] = [
    "body",
    "glass",
    "trim_dark",
    "metal_accent",
    "lamp_headlight",
    "lamp_taillight",
    "lamp_chmsl",
    "lamp_fog",
    "lamp_tail_housing",
    "lamp_reverse",
    "lamp_head_lens",
    "lamp_amber_marker",
    "feature_line",
];

#[derive(Debug, Clone, Copy)]
pub struct RawVertex {
    pub pos: [f32; 3],
    pub norm: [f32; 3],
    pub mat_id: u8,
    pub wheel_id: u8,
    pub flags: u16,
}

#[derive(Debug, Clone, Default)]
pub struct BakedMesh {
    pub vertices: Vec<RawVertex>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct BakeSummary {
    pub bytes: Vec<u8>,
    pub vertex_count: usize,
    pub tri_count: usize,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub wheel_centers: [[f32; 3]; 4],
    pub engine_bay_anchor: [f32; 3],
    pub lamp_bloom_anchors: [[f32; 3]; 7],
    pub lamp_bloom_valid_mask: u32,
    pub warnings: Vec<String>,
}

pub fn map_semantic_material(raw_name: &str) -> Option<u8> {
    let lower = raw_name.trim().to_ascii_lowercase();
    let base = lower.split('.').next().unwrap_or(lower.as_str());
    for (idx, &canon) in MATERIAL_NAMES.iter().enumerate() {
        if base == canon {
            return Some(idx as u8);
        }
    }
    None
}

pub fn detect_wheel_id(name: &str) -> Option<u8> {
    let lower = name.trim().to_ascii_lowercase();
    let base = lower.split('.').next().unwrap_or(lower.as_str());
    match base {
        "wheel_fl" | "front_left_wheel" => Some(1),
        "wheel_fr" | "front_right_wheel" => Some(2),
        "wheel_rl" | "rear_left_wheel" => Some(3),
        "wheel_rr" | "rear_right_wheel" => Some(4),
        _ => None,
    }
}

pub fn pack_glcar(mesh: &BakedMesh, manifest: &VehicleManifest) -> Result<BakeSummary, String> {
    let mut warnings = Vec::new();
    if mesh.vertices.is_empty() || mesh.indices.is_empty() {
        return Err("baked mesh is empty".to_owned());
    }
    if mesh.vertices.len() > GLCAR_MAX_VERTICES {
        return Err(format!(
            "vertex count {} exceeds GL_UNSIGNED_SHORT hard limit {}",
            mesh.vertices.len(),
            GLCAR_MAX_VERTICES
        ));
    }
    if !mesh.indices.len().is_multiple_of(3) {
        return Err("index count must be a multiple of 3".to_owned());
    }
    let tri_count = mesh.indices.len() / 3;
    if tri_count > GLCAR_MAX_TRIS {
        return Err(format!(
            "triangle count {tri_count} exceeds hard GC2000 limit {GLCAR_MAX_TRIS}"
        ));
    }
    if tri_count > GLCAR_WARN_TRIS {
        warnings.push(format!(
            "triangle count {tri_count} exceeds recommended budget {GLCAR_WARN_TRIS}"
        ));
    }

    let (bbox_min, bbox_max) = compute_bbox(&mesh.vertices)?;
    check_coordinate_conventions(bbox_min, bbox_max, &mut warnings);

    let wheel_centers = resolve_wheel_centers(mesh, manifest)?;
    let engine_bay_anchor = manifest.engine_bay_anchor.unwrap_or_else(|| {
        [
            0.0,
            bbox_min[1] + (bbox_max[1] - bbox_min[1]) * 0.62,
            bbox_min[2] + (bbox_max[2] - bbox_min[2]) * 0.80,
        ]
    });
    let (lamp_bloom_anchors, lamp_bloom_valid_mask) = resolve_lamp_anchors(mesh, manifest);

    let total_bytes = mesh
        .vertices
        .len()
        .checked_mul(16)
        .and_then(|v| {
            mesh.indices
                .len()
                .checked_mul(2)
                .and_then(|i| v.checked_add(i))
        })
        .and_then(|p| p.checked_add(GLCAR_HEADER_BYTES))
        .ok_or_else(|| "packed .glcar size overflow".to_owned())?;
    if total_bytes > MAX_GLCAR_FILE_BYTES {
        return Err(format!(
            "packed .glcar size {total_bytes} bytes exceeds runtime limit {MAX_GLCAR_FILE_BYTES} bytes (512 KiB)"
        ));
    }
    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(&GLCAR_MAGIC);
    out.extend_from_slice(&GLCAR_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // CRC32 placeholder at bytes 12..16

    write_fixed_str::<32>(&mut out, &manifest.id)?;
    write_fixed_str::<64>(&mut out, &manifest.display_name)?;
    out.extend_from_slice(&manifest.scale_fit.to_le_bytes());
    write_vec3(&mut out, bbox_min);
    write_vec3(&mut out, bbox_max);
    for wc in wheel_centers {
        write_vec3(&mut out, wc);
    }
    write_vec3(&mut out, engine_bay_anchor);
    for anchor in lamp_bloom_anchors {
        write_vec3(&mut out, anchor);
    }
    out.extend_from_slice(&lamp_bloom_valid_mask.to_le_bytes());
    out.extend_from_slice(&manifest.ieloop_overlay_fit[0].to_le_bytes());
    out.extend_from_slice(&manifest.ieloop_overlay_fit[1].to_le_bytes());
    out.extend_from_slice(&(mesh.vertices.len() as u32).to_le_bytes());
    out.extend_from_slice(&(mesh.indices.len() as u32).to_le_bytes());
    debug_assert_eq!(out.len(), GLCAR_HEADER_BYTES);

    for v in &mesh.vertices {
        if v.mat_id > GLCAR_MAX_MAT_ID {
            return Err(format!("invalid material id {}", v.mat_id));
        }
        if v.wheel_id > GLCAR_MAX_WHEEL_ID {
            return Err(format!("invalid wheel id {}", v.wheel_id));
        }
        if !is_valid_vertex_flags(v.flags) {
            return Err(format!("unsupported vertex flags 0x{:04x}", v.flags));
        }
        let qpos = quantize_pos(v.pos, bbox_min, bbox_max);
        let qnrm = quantize_norm(v.norm);
        for c in qpos {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for c in qnrm {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.push(v.mat_id);
        out.push(v.wheel_id);
        out.extend_from_slice(&v.flags.to_le_bytes());
    }
    for &idx in &mesh.indices {
        if (idx as usize) >= mesh.vertices.len() {
            return Err(format!(
                "index {idx} out of bounds for {} vertices",
                mesh.vertices.len()
            ));
        }
        out.extend_from_slice(&(idx as u16).to_le_bytes());
    }

    let crc = crc32_ieee(&out[16..]);
    out[12..16].copy_from_slice(&crc.to_le_bytes());

    Ok(BakeSummary {
        bytes: out,
        vertex_count: mesh.vertices.len(),
        tri_count,
        bbox_min,
        bbox_max,
        wheel_centers,
        engine_bay_anchor,
        lamp_bloom_anchors,
        lamp_bloom_valid_mask,
        warnings,
    })
}

fn compute_bbox(verts: &[RawVertex]) -> Result<([f32; 3], [f32; 3]), String> {
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    for v in verts {
        for k in 0..3 {
            if !v.pos[k].is_finite() || !v.norm[k].is_finite() {
                return Err("non-finite vertex position or normal".to_owned());
            }
            if v.pos[k] < mn[k] {
                mn[k] = v.pos[k];
            }
            if v.pos[k] > mx[k] {
                mx[k] = v.pos[k];
            }
        }
    }
    for k in 0..3 {
        if mx[k] - mn[k] > 20.0 {
            return Err(format!(
                "mesh bounding extent on axis {k} exceeds 20 m ({:.2} m); check metric scale",
                mx[k] - mn[k]
            ));
        }
    }
    Ok((mn, mx))
}

fn check_coordinate_conventions(mn: [f32; 3], mx: [f32; 3], warnings: &mut Vec<String>) {
    if mn[1].abs() > 0.05 {
        warnings.push(format!(
            "ground plane warning: bbox_min.y = {:.4} m (expected near 0.0 m)",
            mn[1]
        ));
    }
    let length = mx[2] - mn[2];
    let width = mx[0] - mn[0];
    if width > length {
        warnings.push(format!(
            "orientation warning: X width ({width:.2} m) exceeds Z length ({length:.2} m); expected +Z front"
        ));
    }
}

fn resolve_wheel_centers(
    mesh: &BakedMesh,
    manifest: &VehicleManifest,
) -> Result<[[f32; 3]; 4], String> {
    if let Some(explicit) = manifest.wheel_centers {
        return Ok(explicit);
    }
    let mut mins = [[f32::INFINITY; 3]; 4];
    let mut maxs = [[f32::NEG_INFINITY; 3]; 4];
    let mut counts = [0usize; 4];
    for v in &mesh.vertices {
        if (1..=4).contains(&v.wheel_id) {
            let wi = usize::from(v.wheel_id - 1);
            counts[wi] += 1;
            for k in 0..3 {
                mins[wi][k] = mins[wi][k].min(v.pos[k]);
                maxs[wi][k] = maxs[wi][k].max(v.pos[k]);
            }
        }
    }
    let mut out = [[0.0f32; 3]; 4];
    for wi in 0..4 {
        if counts[wi] == 0 {
            return Err(format!(
                "wheel slot {} missing from mesh and manifest wheel_centers omitted",
                wi + 1
            ));
        }
        for k in 0..3 {
            out[wi][k] = 0.5 * (mins[wi][k] + maxs[wi][k]);
        }
    }
    Ok(out)
}

fn resolve_lamp_anchors(mesh: &BakedMesh, manifest: &VehicleManifest) -> ([[f32; 3]; 7], u32) {
    let auto = [
        material_side_centroid(mesh, MAT_LAMP_HEADLIGHT, Some(-1)),
        material_side_centroid(mesh, MAT_LAMP_HEADLIGHT, Some(1)),
        material_side_centroid(mesh, MAT_LAMP_TAILLIGHT, Some(-1)),
        material_side_centroid(mesh, MAT_LAMP_TAILLIGHT, Some(1)),
        material_side_centroid(mesh, MAT_LAMP_FOG, Some(-1)),
        material_side_centroid(mesh, MAT_LAMP_FOG, Some(1)),
        material_side_centroid(mesh, MAT_LAMP_CHMSL, None),
    ];
    let overrides = [
        manifest.lamp_bloom_anchors.front_l,
        manifest.lamp_bloom_anchors.front_r,
        manifest.lamp_bloom_anchors.rear_l,
        manifest.lamp_bloom_anchors.rear_r,
        manifest.lamp_bloom_anchors.fog_l,
        manifest.lamp_bloom_anchors.fog_r,
        manifest.lamp_bloom_anchors.chmsl,
    ];
    let mut anchors = [[0.0f32; 3]; 7];
    let mut mask = 0u32;
    for i in 0..7 {
        if let Some(pt) = overrides[i].or(auto[i]) {
            anchors[i] = pt;
            mask |= 1u32 << i;
        }
    }
    (anchors, mask)
}

fn material_side_centroid(mesh: &BakedMesh, mat_id: u8, side_x: Option<i8>) -> Option<[f32; 3]> {
    let mut acc = [0.0f64; 3];
    let mut count = 0u64;
    for v in &mesh.vertices {
        if v.mat_id != mat_id {
            continue;
        }
        if let Some(s) = side_x
            && ((s < 0 && v.pos[0] >= 0.0) || (s > 0 && v.pos[0] <= 0.0))
        {
            continue;
        }
        acc[0] += f64::from(v.pos[0]);
        acc[1] += f64::from(v.pos[1]);
        acc[2] += f64::from(v.pos[2]);
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let inv = 1.0 / (count as f64);
    Some([
        (acc[0] * inv) as f32,
        (acc[1] * inv) as f32,
        (acc[2] * inv) as f32,
    ])
}

pub fn quantize_pos(pos: [f32; 3], mn: [f32; 3], mx: [f32; 3]) -> [i16; 3] {
    let mut q = [0i16; 3];
    for k in 0..3 {
        let span = mx[k] - mn[k];
        let u = if span > 1e-9 {
            ((pos[k] - mn[k]) / span).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let scaled = (u * 65_534.0 - 32_767.0).round().clamp(-32_767.0, 32_767.0);
        q[k] = scaled as i16;
    }
    q
}

pub fn quantize_norm(norm: [f32; 3]) -> [i16; 3] {
    let len = (norm[0] * norm[0] + norm[1] * norm[1] + norm[2] * norm[2]).sqrt();
    let unit = if len > 1e-6 {
        [norm[0] / len, norm[1] / len, norm[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    };
    [
        (unit[0] * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16,
        (unit[1] * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16,
        (unit[2] * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16,
    ]
}

fn write_fixed_str<const N: usize>(out: &mut Vec<u8>, s: &str) -> Result<(), String> {
    let bytes = s.as_bytes();
    if bytes.len() > N {
        return Err(format!("string '{s}' exceeds fixed limit of {N} bytes"));
    }
    let mut buf = [0u8; N];
    buf[..bytes.len()].copy_from_slice(bytes);
    out.extend_from_slice(&buf);
    Ok(())
}

fn write_vec3(out: &mut Vec<u8>, v: [f32; 3]) {
    out.extend_from_slice(&v[0].to_le_bytes());
    out.extend_from_slice(&v[1].to_le_bytes());
    out.extend_from_slice(&v[2].to_le_bytes());
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut b = 0usize;
        while b < 8 {
            c = if (c & 1) != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            b += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = CRC32_TABLE[idx] ^ (crc >> 8);
    }
    !crc
}
