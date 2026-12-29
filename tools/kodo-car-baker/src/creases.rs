// SPDX-License-Identifier: GPL-3.0-or-later
//! Automatic `body <-> glass` boundary and sharp dihedral crease `feature_line` ribbon generator
//! plus deterministic vertex welding for compact `GLCAR1` packing.

use crate::glcar_write::{
    BakedMesh, GLCAR_MAX_TRIS, MAT_BODY, MAT_FEATURE_LINE, MAT_GLASS, RawVertex,
    VERT_FLAG_FEATURE_EDGE_NEG, VERT_FLAG_FEATURE_EDGE_POS, VERT_FLAG_FEATURE_LINE, quantize_norm,
    quantize_pos,
};
use crate::math::{cross3, dist3, dot3, face_normal_or_zero, len3, normalize3};
use std::collections::BTreeMap;

/// Outward surface-normal offset (`+2.4 mm`) eliminating depth-buffer Z-fighting on GC2000.
const FEATURE_LINE_NORMAL_OFFSET_M: f32 = 0.0024;
/// Minimum edge length (`12 mm`) for dihedral body creases to skip noisy micro-slivers.
const MIN_BODY_CREASE_LEN_M: f32 = 0.012;
/// Smooth vertex-normal agreement threshold: edges shaded smoothly across both faces are skipped.
const SMOOTH_VERTEX_NORMAL_DOT: f32 = 0.92;

type PosKey = (i32, i32, i32);

#[derive(Clone)]
struct EdgeAdj {
    p0: [f32; 3],
    p1: [f32; 3],
    has_body: bool,
    has_glass: bool,
    glass_tri_count: u16,
    body_face_normals: Vec<[f32; 3]>,
    body_vert_normals: Vec<[f32; 3]>,
    all_normals: Vec<[f32; 3]>,
}

struct RibbonCandidate {
    p0: [f32; 3],
    p1: [f32; 3],
    normal: [f32; 3],
    priority: u8, // 0 = body<->glass boundary / glass perimeter, 1 = sharp body crease
    sharpness: f32,
}

/// Detect `body <-> glass` boundaries, open `glass` perimeters, and sharp `body` dihedral
/// creases (`angle >= crease_angle_deg`) and append thin `feature_line` (`mat = 12`) ribbons.
pub fn append_auto_feature_lines(
    mesh: &mut BakedMesh,
    crease_angle_deg: f32,
    ribbon_width_m: f32,
    warnings: &mut Vec<String>,
) -> usize {
    let cos_thresh = crease_angle_deg.to_radians().cos();
    let edges = collect_edge_adjacency(mesh);
    let mut candidates = select_ribbon_candidates(&edges, cos_thresh);

    // Prioritize window boundaries first, then sharpest body creases, within hard triangle budget.
    candidates.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.sharpness.total_cmp(&b.sharpness))
    });

    let existing_tris = mesh.indices.len() / 3;
    let remaining_tris = GLCAR_MAX_TRIS.saturating_sub(existing_tris);
    let max_ribbons = remaining_tris / 2;
    if candidates.len() > max_ribbons {
        warnings.push(format!(
            "capped auto feature-line ribbons from {} to {} to stay within {} triangle limit",
            candidates.len(),
            max_ribbons,
            GLCAR_MAX_TRIS
        ));
        candidates.truncate(max_ribbons);
    }

    let half_w = ribbon_width_m * 0.5;
    let mut emitted = 0usize;
    for cand in &candidates {
        if push_ribbon_quad(mesh, cand.p0, cand.p1, cand.normal, half_w) {
            emitted += 1;
        }
    }
    emitted
}

fn collect_edge_adjacency(mesh: &BakedMesh) -> BTreeMap<(PosKey, PosKey), EdgeAdj> {
    let mut edges: BTreeMap<(PosKey, PosKey), EdgeAdj> = BTreeMap::new();
    for tri in mesh.indices.as_chunks::<3>().0 {
        let (Some(va), Some(vb), Some(vc)) = (
            mesh.vertices.get(tri[0] as usize),
            mesh.vertices.get(tri[1] as usize),
            mesh.vertices.get(tri[2] as usize),
        ) else {
            continue;
        };
        if va.wheel_id != 0 || !matches!(va.mat_id, MAT_BODY | MAT_GLASS) {
            continue;
        }
        let raw_tn = face_normal_or_zero(va.pos, vb.pos, vc.pos);
        if raw_tn == [0.0, 0.0, 0.0] {
            continue;
        }
        // Align geometric face normal with vertex normal orientation so even an inverted
        // user-authored glass pane emits outward-offset feature_line ribbons.
        let tri_vnorm = normalize3([
            va.norm[0] + vb.norm[0] + vc.norm[0],
            va.norm[1] + vb.norm[1] + vc.norm[1],
            va.norm[2] + vb.norm[2] + vc.norm[2],
        ]);
        let tn = if dot3(raw_tn, tri_vnorm) < 0.0 {
            [-raw_tn[0], -raw_tn[1], -raw_tn[2]]
        } else {
            raw_tn
        };
        for (v0, v1) in [(va, vb), (vb, vc), (vc, va)] {
            let ka = snap_pos(v0.pos);
            let kb = snap_pos(v1.pos);
            if ka == kb {
                continue;
            }
            let (key, p0, p1) = if ka < kb {
                ((ka, kb), v0.pos, v1.pos)
            } else {
                ((kb, ka), v1.pos, v0.pos)
            };
            let entry = edges.entry(key).or_insert_with(|| EdgeAdj {
                p0,
                p1,
                has_body: false,
                has_glass: false,
                glass_tri_count: 0,
                body_face_normals: Vec::new(),
                body_vert_normals: Vec::new(),
                all_normals: Vec::new(),
            });
            let avg_vnorm = normalize3([
                v0.norm[0] + v1.norm[0],
                v0.norm[1] + v1.norm[1],
                v0.norm[2] + v1.norm[2],
            ]);
            if va.mat_id == MAT_BODY {
                entry.has_body = true;
                entry.body_face_normals.push(tn);
                entry.body_vert_normals.push(avg_vnorm);
            } else {
                entry.has_glass = true;
                entry.glass_tri_count = entry.glass_tri_count.saturating_add(1);
            }
            entry.all_normals.push(tn);
        }
    }
    edges
}

fn select_ribbon_candidates(
    edges: &BTreeMap<(PosKey, PosKey), EdgeAdj>,
    cos_thresh: f32,
) -> Vec<RibbonCandidate> {
    let mut candidates = Vec::new();
    for adj in edges.values() {
        let edge_len = dist3(adj.p0, adj.p1);
        if edge_len < 0.004 {
            continue;
        }
        let is_glass_boundary =
            (adj.has_body && adj.has_glass) || (adj.has_glass && adj.glass_tri_count == 1);
        if is_glass_boundary {
            candidates.push(RibbonCandidate {
                p0: adj.p0,
                p1: adj.p1,
                normal: average_normal(&adj.all_normals),
                priority: 0,
                sharpness: -1.0,
            });
            continue;
        }
        if adj.has_body && adj.body_face_normals.len() >= 2 && edge_len >= MIN_BODY_CREASE_LEN_M {
            let min_face_dot = min_pairwise_dot(&adj.body_face_normals);
            let min_vert_dot = min_pairwise_dot(&adj.body_vert_normals);
            // Require both sharp geometric dihedral and non-smooth vertex normals across the edge,
            // so smooth curved tubes/mirrors do not receive spurious crease ribbons.
            if min_face_dot < cos_thresh
                && min_face_dot > -0.85
                && min_vert_dot < SMOOTH_VERTEX_NORMAL_DOT
            {
                candidates.push(RibbonCandidate {
                    p0: adj.p0,
                    p1: adj.p1,
                    normal: average_normal(&adj.body_face_normals),
                    priority: 1,
                    sharpness: min_face_dot,
                });
            }
        }
    }
    candidates
}

/// Emit a single outward-offset `feature_line` (`mat = 12`) 3D ribbon strip along `p0 -> p1`.
pub fn push_ribbon_quad(
    mesh: &mut BakedMesh,
    p0: [f32; 3],
    p1: [f32; 3],
    surface_norm: [f32; 3],
    half_width_m: f32,
) -> bool {
    let dir = normalize3([p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]]);
    let n = normalize3(surface_norm);
    let side_raw = cross3(n, dir);
    let side_len = len3(side_raw);
    if side_len < 1e-5 {
        return false;
    }
    let side = [
        side_raw[0] / side_len * half_width_m,
        side_raw[1] / side_len * half_width_m,
        side_raw[2] / side_len * half_width_m,
    ];
    let c0 = [
        p0[0] + n[0] * FEATURE_LINE_NORMAL_OFFSET_M,
        p0[1] + n[1] * FEATURE_LINE_NORMAL_OFFSET_M,
        p0[2] + n[2] * FEATURE_LINE_NORMAL_OFFSET_M,
    ];
    let c1 = [
        p1[0] + n[0] * FEATURE_LINE_NORMAL_OFFSET_M,
        p1[1] + n[1] * FEATURE_LINE_NORMAL_OFFSET_M,
        p1[2] + n[2] * FEATURE_LINE_NORMAL_OFFSET_M,
    ];
    let neg_flags = VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_NEG;
    let pos_flags = VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_POS;
    let corners = [
        (
            [c0[0] - side[0], c0[1] - side[1], c0[2] - side[2]],
            neg_flags,
        ),
        (
            [c1[0] - side[0], c1[1] - side[1], c1[2] - side[2]],
            neg_flags,
        ),
        (
            [c1[0] + side[0], c1[1] + side[1], c1[2] + side[2]],
            pos_flags,
        ),
        (
            [c0[0] + side[0], c0[1] + side[1], c0[2] + side[2]],
            pos_flags,
        ),
    ];
    let base = mesh.vertices.len() as u32;
    for (pos, flags) in corners {
        mesh.vertices.push(RawVertex {
            pos,
            norm: n,
            mat_id: MAT_FEATURE_LINE,
            wheel_id: 0,
            flags,
        });
    }
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    true
}

/// Deterministically weld identical quantized `(pos, norm, mat_id, wheel_id, flags)` vertices,
/// strip degenerate triangles, and compact out any unreferenced vertices.
pub fn weld_mesh(mesh: &BakedMesh) -> BakedMesh {
    if mesh.vertices.is_empty() || mesh.indices.is_empty() {
        return BakedMesh::default();
    }
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    for v in &mesh.vertices {
        for k in 0..3 {
            mn[k] = mn[k].min(v.pos[k]);
            mx[k] = mx[k].max(v.pos[k]);
        }
    }

    type WeldKey = ([i16; 3], [i16; 3], u8, u8, u16);
    let mut map: BTreeMap<WeldKey, u32> = BTreeMap::new();
    let mut remap = Vec::with_capacity(mesh.vertices.len());
    let mut welded_verts = Vec::with_capacity(mesh.vertices.len());

    for v in &mesh.vertices {
        let key: WeldKey = (
            quantize_pos(v.pos, mn, mx),
            quantize_norm(v.norm),
            v.mat_id,
            v.wheel_id,
            v.flags,
        );
        let new_idx = if let Some(&idx) = map.get(&key) {
            idx
        } else {
            let idx = welded_verts.len() as u32;
            welded_verts.push(*v);
            map.insert(key, idx);
            idx
        };
        remap.push(new_idx);
    }

    // Filter degenerate triangles and compact vertices to only referenced ones.
    let mut used = vec![u32::MAX; welded_verts.len()];
    let mut compact_verts = Vec::with_capacity(welded_verts.len());
    let mut compact_indices = Vec::with_capacity(mesh.indices.len());
    for tri in mesh.indices.as_chunks::<3>().0 {
        let i0 = remap[tri[0] as usize];
        let i1 = remap[tri[1] as usize];
        let i2 = remap[tri[2] as usize];
        if i0 == i1 || i1 == i2 || i2 == i0 {
            continue;
        }
        for old in [i0, i1, i2] {
            let slot = &mut used[old as usize];
            if *slot == u32::MAX {
                *slot = compact_verts.len() as u32;
                compact_verts.push(welded_verts[old as usize]);
            }
            compact_indices.push(*slot);
        }
    }

    BakedMesh {
        vertices: compact_verts,
        indices: compact_indices,
    }
}

fn snap_pos(p: [f32; 3]) -> PosKey {
    (
        (p[0] * 2_000.0).round() as i32,
        (p[1] * 2_000.0).round() as i32,
        (p[2] * 2_000.0).round() as i32,
    )
}

fn average_normal(normals: &[[f32; 3]]) -> [f32; 3] {
    let mut sum = [0.0f32; 3];
    for n in normals {
        sum[0] += n[0];
        sum[1] += n[1];
        sum[2] += n[2];
    }
    let l = len3(sum);
    if l > 1e-6 {
        [sum[0] / l, sum[1] / l, sum[2] / l]
    } else {
        normals.first().copied().unwrap_or([0.0, 1.0, 0.0])
    }
}

fn min_pairwise_dot(normals: &[[f32; 3]]) -> f32 {
    let mut best = 1.0f32;
    for i in 0..normals.len() {
        for j in (i + 1)..normals.len() {
            let d = dot3(normals[i], normals[j]);
            if d < best {
                best = d;
            }
        }
    }
    best
}
