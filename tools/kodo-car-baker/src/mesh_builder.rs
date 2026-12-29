// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared triangle/tube/ribbon mesh builder and body-hull surface raycasters.

use crate::glcar_write::{
    BakedMesh, MAT_FEATURE_LINE, RawVertex, VERT_FLAG_FEATURE_EDGE_NEG, VERT_FLAG_FEATURE_EDGE_POS,
    VERT_FLAG_FEATURE_LINE,
};
use crate::math::{add3, cross3, dot3, len3, normalize3, scale3, sub3, tri_normal};
use std::f32::consts::PI;

pub type Tri3 = [[f32; 3]; 3];

pub struct MeshBuilder {
    pub mesh: BakedMesh,
}

impl MeshBuilder {
    pub fn new() -> Self {
        Self {
            mesh: BakedMesh::default(),
        }
    }

    pub fn push_vert(&mut self, pos: [f32; 3], norm: [f32; 3], mat_id: u8, wheel_id: u8) -> u32 {
        let flags = if mat_id == MAT_FEATURE_LINE {
            VERT_FLAG_FEATURE_LINE
        } else {
            0
        };
        self.push_vert_with_flags(pos, norm, mat_id, wheel_id, flags)
    }

    pub fn push_vert_with_flags(
        &mut self,
        pos: [f32; 3],
        norm: [f32; 3],
        mat_id: u8,
        wheel_id: u8,
        flags: u16,
    ) -> u32 {
        let id = self.mesh.vertices.len() as u32;
        self.mesh.vertices.push(RawVertex {
            pos,
            norm: normalize3(norm),
            mat_id,
            wheel_id,
            flags,
        });
        id
    }

    pub fn push_flat_tri(
        &mut self,
        a: [f32; 3],
        b: [f32; 3],
        c: [f32; 3],
        mat_id: u8,
        wheel_id: u8,
    ) {
        let n = tri_normal(a, b, c);
        let i0 = self.push_vert(a, n, mat_id, wheel_id);
        let i1 = self.push_vert(b, n, mat_id, wheel_id);
        let i2 = self.push_vert(c, n, mat_id, wheel_id);
        self.mesh.indices.extend_from_slice(&[i0, i1, i2]);
    }

    /// Share 4 vertices across the 2 triangles of a flat quad (saves 33% VBO bytes vs 6 verts).
    pub fn push_flat_quad(
        &mut self,
        a: [f32; 3],
        b: [f32; 3],
        c: [f32; 3],
        d: [f32; 3],
        mat_id: u8,
        wheel_id: u8,
    ) {
        let n = tri_normal(a, b, c);
        let i0 = self.push_vert(a, n, mat_id, wheel_id);
        let i1 = self.push_vert(b, n, mat_id, wheel_id);
        let i2 = self.push_vert(c, n, mat_id, wheel_id);
        let i3 = self.push_vert(d, n, mat_id, wheel_id);
        self.mesh
            .indices
            .extend_from_slice(&[i0, i1, i2, i0, i2, i3]);
    }

    pub fn add_tube_3d<F>(
        &mut self,
        pts: &[[f32; 3]],
        radius_fn: F,
        segs: usize,
        mat_id: u8,
        wheel_id: u8,
        closed: bool,
    ) where
        F: Fn(f32) -> f32,
    {
        if pts.len() < 2 || segs < 3 {
            return;
        }
        let mut rings = Vec::with_capacity(pts.len());
        let denom = (pts.len() - 1) as f32;
        let mut prev_b: Option<[f32; 3]> = None;
        for (i, &pt) in pts.iter().enumerate() {
            let (p_prev, p_next) = if closed {
                (
                    pts[(i + pts.len() - 1) % pts.len()],
                    pts[(i + 1) % pts.len()],
                )
            } else {
                (pts[i.saturating_sub(1)], pts[(i + 1).min(pts.len() - 1)])
            };
            let t = normalize3(sub3(p_next, p_prev));
            let b = match prev_b {
                Some(pb) => {
                    let proj = sub3(pb, scale3(t, dot3(pb, t)));
                    if len3(proj) > 1e-4 {
                        normalize3(proj)
                    } else {
                        let up = if t[1].abs() > 0.92 {
                            [0.0, 0.0, 1.0]
                        } else {
                            [0.0, 1.0, 0.0]
                        };
                        normalize3(cross3(t, up))
                    }
                }
                None => {
                    let up = if t[1].abs() > 0.92 {
                        [0.0, 0.0, 1.0]
                    } else {
                        [0.0, 1.0, 0.0]
                    };
                    normalize3(cross3(t, up))
                }
            };
            prev_b = Some(b);
            let n0 = cross3(b, t);
            let r = radius_fn((i as f32) / denom);
            let mut ring = Vec::with_capacity(segs);
            for k in 0..segs {
                let a = (k as f32 / segs as f32) * PI * 2.0;
                let (sa, ca) = a.sin_cos();
                let o = add3(scale3(b, ca), scale3(n0, sa));
                ring.push(self.push_vert(add3(pt, scale3(o, r)), o, mat_id, wheel_id));
            }
            rings.push(ring);
        }
        let n_span = if closed { rings.len() } else { rings.len() - 1 };
        for i in 0..n_span {
            let r0 = &rings[i];
            let r1 = &rings[(i + 1) % rings.len()];
            for k in 0..segs {
                let kn = (k + 1) % segs;
                self.mesh
                    .indices
                    .extend_from_slice(&[r0[k], r1[k], r1[kn], r0[k], r1[kn], r0[kn]]);
            }
        }
    }

    pub fn add_ribbon_polyline(
        &mut self,
        pts: &[[f32; 3]],
        norms: &[[f32; 3]],
        half_width: f32,
        mat_id: u8,
    ) {
        if pts.len() < 2 || pts.len() != norms.len() {
            return;
        }
        let mut left_ids = Vec::with_capacity(pts.len());
        let mut right_ids = Vec::with_capacity(pts.len());
        for i in 0..pts.len() {
            let p_prev = pts[i.saturating_sub(1)];
            let p_next = pts[(i + 1).min(pts.len() - 1)];
            let tangent = normalize3(sub3(p_next, p_prev));
            let n = normalize3(norms[i]);
            let side_raw = cross3(n, tangent);
            let side = if len3(side_raw) > 1e-5 {
                scale3(normalize3(side_raw), half_width)
            } else {
                [half_width, 0.0, 0.0]
            };
            let (left_flags, right_flags) = if mat_id == MAT_FEATURE_LINE {
                (
                    VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_NEG,
                    VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_POS,
                )
            } else {
                (0, 0)
            };
            left_ids.push(self.push_vert_with_flags(sub3(pts[i], side), n, mat_id, 0, left_flags));
            right_ids.push(self.push_vert_with_flags(
                add3(pts[i], side),
                n,
                mat_id,
                0,
                right_flags,
            ));
        }
        for i in 0..(pts.len() - 1) {
            self.mesh.indices.extend_from_slice(&[
                left_ids[i],
                left_ids[i + 1],
                right_ids[i + 1],
                left_ids[i],
                right_ids[i + 1],
                right_ids[i],
            ]);
        }
    }
}

pub struct BodySurface {
    pub front_tris: Vec<Tri3>,
    pub rear_tris: Vec<Tri3>,
    pub all_tris: Vec<Tri3>,
}

impl BodySurface {
    pub fn raycast_z(&self, rx: f32, ry: f32, z_dir: f32) -> f32 {
        let tris = if z_dir > 0.0 {
            &self.front_tris
        } else {
            &self.rear_tris
        };
        let mut best_z = if z_dir > 0.0 { -99.0f32 } else { 99.0f32 };
        let mut hit = false;
        for &[a, b, c] in tris {
            let min_x = a[0].min(b[0]).min(c[0]) - 0.002;
            let max_x = a[0].max(b[0]).max(c[0]) + 0.002;
            if rx < min_x || rx > max_x {
                continue;
            }
            let min_y = a[1].min(b[1]).min(c[1]) - 0.002;
            let max_y = a[1].max(b[1]).max(c[1]) + 0.002;
            if ry < min_y || ry > max_y {
                continue;
            }
            let (v0x, v0y) = (b[0] - a[0], b[1] - a[1]);
            let (v1x, v1y) = (c[0] - a[0], c[1] - a[1]);
            let denom = v0x * v1y - v0y * v1x;
            if denom.abs() < 1e-9 {
                continue;
            }
            let (px, py) = (rx - a[0], ry - a[1]);
            let u = (px * v1y - py * v1x) / denom;
            let v = (v0x * py - v0y * px) / denom;
            if u >= -0.004 && v >= -0.004 && u + v <= 1.004 {
                let z = a[2] + u * (b[2] - a[2]) + v * (c[2] - a[2]);
                if (z_dir > 0.0 && z > best_z) || (z_dir <= 0.0 && z < best_z) {
                    best_z = z;
                    hit = true;
                }
            }
        }
        if hit {
            best_z
        } else if z_dir > 0.0 {
            2.21 - 0.45 * rx * rx
        } else {
            -2.20 + 0.42 * rx * rx
        }
    }

    pub fn raycast_radial(
        &self,
        theta: f32,
        ry: f32,
        z_dir: f32,
        z_pivot: f32,
        offset: f32,
    ) -> [f32; 3] {
        let tris = if z_dir > 0.0 {
            &self.front_tris
        } else {
            &self.rear_tris
        };
        let dx = theta.sin();
        let dz = theta.cos() * z_dir;
        let mut best_t = -1.0f32;
        for &[a, b, c] in tris {
            let min_y = a[1].min(b[1]).min(c[1]) - 0.003;
            let max_y = a[1].max(b[1]).max(c[1]) + 0.003;
            if ry < min_y || ry > max_y {
                continue;
            }
            let e1 = sub3(b, a);
            let e2 = sub3(c, a);
            let h = [-dz * e2[1], dz * e2[0] - dx * e2[2], dx * e2[1]];
            let det = e1[0] * h[0] + e1[1] * h[1] + e1[2] * h[2];
            if det.abs() < 1e-8 {
                continue;
            }
            let inv = 1.0 / det;
            let s = [-a[0], ry - a[1], z_pivot - a[2]];
            let u = (s[0] * h[0] + s[1] * h[1] + s[2] * h[2]) * inv;
            if !(-0.004..=1.004).contains(&u) {
                continue;
            }
            let q = cross3(s, e1);
            let v = (dx * q[0] + dz * q[2]) * inv;
            if v < -0.004 || u + v > 1.004 {
                continue;
            }
            let t = (e2[0] * q[0] + e2[1] * q[1] + e2[2] * q[2]) * inv;
            if t > best_t {
                best_t = t;
            }
        }
        let r_hit = if best_t > 0.0 { best_t + offset } else { 0.90 };
        [dx * r_hit, ry, z_pivot + dz * r_hit]
    }

    /// Raycast straight down from above (`+Y -> -Y`) onto the body hull, returning `(pos, normal)`.
    pub fn project_down(&self, rx: f32, rz: f32, offset: f32) -> Option<([f32; 3], [f32; 3])> {
        let mut best_y = -99.0f32;
        let mut best_n = [0.0, 1.0, 0.0];
        let mut hit = false;
        for &[a, b, c] in &self.all_tris {
            let min_x = a[0].min(b[0]).min(c[0]) - 0.002;
            let max_x = a[0].max(b[0]).max(c[0]) + 0.002;
            if rx < min_x || rx > max_x {
                continue;
            }
            let min_z = a[2].min(b[2]).min(c[2]) - 0.002;
            let max_z = a[2].max(b[2]).max(c[2]) + 0.002;
            if rz < min_z || rz > max_z {
                continue;
            }
            let (v0x, v0z) = (b[0] - a[0], b[2] - a[2]);
            let (v1x, v1z) = (c[0] - a[0], c[2] - a[2]);
            let denom = v0x * v1z - v0z * v1x;
            if denom.abs() < 1e-9 {
                continue;
            }
            let (px, pz) = (rx - a[0], rz - a[2]);
            let u = (px * v1z - pz * v1x) / denom;
            let v = (v0x * pz - v0z * px) / denom;
            if u >= -0.004 && v >= -0.004 && u + v <= 1.004 {
                let y = a[1] + u * (b[1] - a[1]) + v * (c[1] - a[1]);
                if y > best_y {
                    let mut n = tri_normal(a, b, c);
                    if n[1] < 0.0 {
                        n = [-n[0], -n[1], -n[2]];
                    }
                    best_y = y;
                    best_n = n;
                    hit = true;
                }
            }
        }
        hit.then(|| (add3([rx, best_y, rz], scale3(best_n, offset)), best_n))
    }

    /// Raycast horizontally outward from the car centerline (`x = 0`) toward `side_sign` (`-1` or `+1`).
    pub fn project_side(
        &self,
        ry: f32,
        rz: f32,
        side_sign: f32,
        offset: f32,
    ) -> Option<([f32; 3], [f32; 3])> {
        let mut best_x = 0.0f32;
        let mut best_n = [side_sign, 0.0, 0.0];
        let mut hit = false;
        for &[a, b, c] in &self.all_tris {
            let min_y = a[1].min(b[1]).min(c[1]) - 0.002;
            let max_y = a[1].max(b[1]).max(c[1]) + 0.002;
            if ry < min_y || ry > max_y {
                continue;
            }
            let min_z = a[2].min(b[2]).min(c[2]) - 0.002;
            let max_z = a[2].max(b[2]).max(c[2]) + 0.002;
            if rz < min_z || rz > max_z {
                continue;
            }
            let (v0y, v0z) = (b[1] - a[1], b[2] - a[2]);
            let (v1y, v1z) = (c[1] - a[1], c[2] - a[2]);
            let denom = v0y * v1z - v0z * v1y;
            if denom.abs() < 1e-9 {
                continue;
            }
            let (py, pz) = (ry - a[1], rz - a[2]);
            let u = (py * v1z - pz * v1y) / denom;
            let v = (v0y * pz - v0z * py) / denom;
            if u >= -0.004 && v >= -0.004 && u + v <= 1.004 {
                let x = a[0] + u * (b[0] - a[0]) + v * (c[0] - a[0]);
                if x * side_sign > best_x {
                    let mut n = tri_normal(a, b, c);
                    if n[0] * side_sign < 0.0 {
                        n = [-n[0], -n[1], -n[2]];
                    }
                    best_x = x * side_sign;
                    best_n = n;
                    hit = true;
                }
            }
        }
        hit.then(|| {
            (
                add3([best_x * side_sign, ry, rz], scale3(best_n, offset)),
                best_n,
            )
        })
    }
}
