// SPDX-License-Identifier: GPL-3.0-or-later
//! Clean-room 2014-2016 Mazda3 BM Hatchback parametric 3D body shell and surface projection helpers.

use crate::glcar_write::{MAT_BODY, MAT_TRIM_DARK};
use crate::math::{add3, cross3, eval_cubic_2d, normalize3, smoothstep, sub3};
use crate::mesh_builder::{BodySurface, MeshBuilder, Tri3};
use std::f32::consts::PI;

pub const WHEEL_FRONT_Z: f32 = 1.30;
pub const WHEEL_REAR_Z: f32 = -1.40;
pub const WHEEL_AXLE_Y: f32 = 0.324;
pub const ARCH_RADIUS: f32 = 0.368;
pub const WHEEL_TRACK_X: f32 = 0.778;

const N_Z: usize = 48;
const RING_N: usize = 25;

pub fn build_body_shell(b: &mut MeshBuilder) -> BodySurface {
    let side_top = sample_side_top();
    let plan = sample_plan_half_width();
    let grid = build_body_grid(&side_top, &plan);
    let n_s = grid.len();

    let smooth_norm = compute_grid_normals(&grid);
    let mut vert_cache = vec![u32::MAX; n_s * RING_N];
    let mut front_tris = Vec::new();
    let mut rear_tris = Vec::new();
    let mut all_tris = Vec::new();

    for si in 0..(n_s - 1) {
        for k in 0..RING_N {
            if k == 12 {
                continue;
            }
            let kn = (k + 1) % RING_N;
            let a = get_or_push_grid_vert(b, &grid, &smooth_norm, &mut vert_cache, si, k);
            let bv = get_or_push_grid_vert(b, &grid, &smooth_norm, &mut vert_cache, si, kn);
            let c = get_or_push_grid_vert(b, &grid, &smooth_norm, &mut vert_cache, si + 1, kn);
            let d = get_or_push_grid_vert(b, &grid, &smooth_norm, &mut vert_cache, si + 1, k);
            if k < 12 {
                b.mesh.indices.extend_from_slice(&[a, bv, c, a, c, d]);
            } else {
                b.mesh.indices.extend_from_slice(&[a, bv, d, bv, c, d]);
            }
            let (pa, pb, pc, pd) = (grid[si][k], grid[si][kn], grid[si + 1][kn], grid[si + 1][k]);
            let max_z = pa[2].max(pb[2]).max(pc[2]).max(pd[2]);
            let min_z = pa[2].min(pb[2]).min(pc[2]).min(pd[2]);
            all_tris.push([pa, pb, pc]);
            all_tris.push([pa, pc, pd]);
            if max_z > 1.30 {
                front_tris.push([pa, pb, pc]);
                front_tris.push([pa, pc, pd]);
            }
            if min_z < -1.35 {
                rear_tris.push([pa, pb, pc]);
                rear_tris.push([pa, pc, pd]);
            }
        }
    }

    cap_end_cushion(b, &grid[0], 1.0, &mut front_tris, &mut all_tris);
    cap_end_cushion(b, &grid[n_s - 1], -1.0, &mut rear_tris, &mut all_tris);

    // Matte-dark undertray floor closing the bottom between rockers (shared indexed strip).
    let mut rock_r = Vec::with_capacity(n_s);
    let mut rock_l = Vec::with_capacity(n_s);
    for ring in &grid {
        rock_r.push(b.push_vert(ring[12], [0.0, -1.0, 0.0], MAT_TRIM_DARK, 0));
        rock_l.push(b.push_vert(ring[13], [0.0, -1.0, 0.0], MAT_TRIM_DARK, 0));
    }
    for si in 0..(n_s - 1) {
        b.mesh.indices.extend_from_slice(&[
            rock_r[si],
            rock_l[si],
            rock_l[si + 1],
            rock_r[si],
            rock_l[si + 1],
            rock_r[si + 1],
        ]);
    }

    add_wheel_well_tubs_and_lips(b);
    add_roof_spoiler_edge_and_mirrors(b);

    BodySurface {
        front_tris,
        rear_tris,
        all_tris,
    }
}

fn sample_side_top() -> Vec<[f32; 2]> {
    let s_cad = 2.70f32 / (191.5 - (-175.1));
    let cad_to_zy = |px: f32, py: f32| [1.30 - (px + 175.1) * s_cad, 0.324 - py * s_cad];
    let segs: [[[f32; 2]; 4]; 7] = [
        [
            [-296.3, -48.8],
            [-281.3, -60.1],
            [-256.7, -68.7],
            [-229.0, -74.0],
        ],
        [
            [-229.0, -74.0],
            [-193.0, -81.0],
            [-154.0, -86.8],
            [-117.0, -90.5],
        ],
        [
            [-117.0, -90.5],
            [-80.1, -110.4],
            [-39.0, -131.5],
            [-1.0, -141.8],
        ],
        [
            [-1.0, -141.8],
            [22.6, -147.9],
            [47.2, -149.4],
            [70.8, -149.2],
        ],
        [
            [70.8, -149.2],
            [128.0, -148.2],
            [188.0, -142.8],
            [225.0, -137.2],
        ],
        [
            [225.0, -137.2],
            [244.0, -124.2],
            [262.5, -111.0],
            [277.2, -100.7],
        ],
        [
            [277.2, -100.7],
            [288.5, -96.0],
            [295.7, -89.2],
            [296.8, -81.5],
        ],
    ];
    let mut raw = Vec::with_capacity(segs.len() * 17 + 1);
    for seg in segs {
        for i in 0..=16 {
            let p = eval_cubic_2d(seg[0], seg[1], seg[2], seg[3], i as f32 / 16.0);
            raw.push(cad_to_zy(p[0], p[1]));
        }
    }
    raw.push([-2.210, 0.875]);
    raw
}

fn eval_side_top_y(raw: &[[f32; 2]], z: f32) -> f32 {
    if z >= raw[0][0] {
        return raw[0][1] - (z - raw[0][0]).max(0.0) * 1.1;
    }
    for win in raw.windows(2) {
        let (z0, y0) = (win[0][0], win[0][1]);
        let (z1, y1) = (win[1][0], win[1][1]);
        if z <= z0 && z >= z1 {
            let t = (z0 - z) / (z0 - z1).max(1e-6);
            return y0 + (y1 - y0) * t;
        }
    }
    raw[raw.len() - 1][1]
}

fn sample_plan_half_width() -> Vec<[f32; 2]> {
    let segs: [[[f32; 2]; 4]; 4] = [
        [
            [0.0, -162.0],
            [36.0, -162.0],
            [56.0, -148.0],
            [60.0, -118.0],
        ],
        [[60.0, -118.0], [64.0, -84.0], [62.0, -52.0], [58.0, -16.0]],
        [[58.0, -16.0], [56.0, 26.0], [63.0, 72.0], [61.0, 114.0]],
        [[61.0, 114.0], [58.0, 144.0], [38.0, 158.0], [0.0, 158.0]],
    ];
    let mut raw = Vec::with_capacity(segs.len() * 21);
    for seg in segs {
        for i in 0..=20 {
            let p = eval_cubic_2d(seg[0], seg[1], seg[2], seg[3], i as f32 / 20.0);
            let z = 2.218 - ((p[1] + 162.0) / 320.0) * 4.428;
            let w = (p[0] / 63.2) * 0.904;
            raw.push([z, w]);
        }
    }
    raw
}

fn eval_plan_half_w(raw: &[[f32; 2]], z: f32) -> f32 {
    if z >= raw[0][0] {
        return 0.0;
    }
    for win in raw.windows(2) {
        let (z0, w0) = (win[0][0], win[0][1]);
        let (z1, w1) = (win[1][0], win[1][1]);
        if z <= z0 && z >= z1 {
            let t = (z0 - z) / (z0 - z1).max(1e-6);
            return w0 + (w1 - w0) * t;
        }
    }
    0.0
}

fn build_body_grid(side_top: &[[f32; 2]], plan: &[[f32; 2]]) -> Vec<[[f32; 3]; RING_N]> {
    let mut grid = Vec::with_capacity(N_Z + 1);
    for i in 0..=N_Z {
        let u = i as f32 / N_Z as f32;
        let c = 0.5 - 0.5 * (u * PI).cos();
        let blend = 0.65 * u + 0.35 * c;
        let z = 2.206 - blend * (2.206 + 2.200);
        grid.push(build_body_ring(side_top, plan, z));
    }
    grid
}

fn build_body_ring(side_top: &[[f32; 2]], plan: &[[f32; 2]], z: f32) -> [[f32; 3]; RING_N] {
    let w_max = eval_plan_half_w(plan, z).max(0.16);
    let y_crown = eval_side_top_y(side_top, z);
    let w_norm = (w_max / 0.904).min(1.0);

    let y_rock = if z > 1.75 {
        0.190 + smoothstep(1.75, 2.21, z) * 0.032
    } else if z < -1.45 {
        0.195 + smoothstep(-1.45, -2.20, z) * 0.115
    } else {
        0.190
    };

    let mut y_belt = if z > 0.87 {
        let f = (z - 0.87) / (2.21 - 0.87);
        0.935 - 0.285 * f.powf(1.18)
    } else if z > -1.40 {
        let f = (0.87 - z) / (0.87 + 1.40);
        0.935 + 0.115 * f
    } else {
        let f = (-1.40 - z) / (2.21 - 1.40);
        1.050 - 0.115 * f * f
    };
    y_belt = y_belt.min(y_crown - 0.035);

    let in_cabin = smoothstep(0.95, 0.72, z) * smoothstep(-2.14, -1.96, z);
    let w_roof_base = if z > 0.87 {
        w_max * 0.74
    } else if z > -1.65 {
        0.538 - 0.025 * ((-z - 0.1) / 1.55).max(0.0)
    } else {
        (w_max * 0.76).min(0.515)
    };
    let w_roof = (w_max * 0.84).min(w_roof_base);
    let y_roof = y_crown - (0.026 + 0.022 * in_cabin) * (w_roof / 0.50).min(1.0);

    let w_belt = w_max * if z > 0.87 || z < -1.85 { 0.91 } else { 0.895 };
    let w_rock = w_max
        * if z > 1.70 {
            0.86
        } else if z < -1.65 {
            0.88
        } else {
            0.895
        };
    let y_max = y_rock + (y_belt - y_rock) * 0.52;
    let dy_g = (y_roof - y_belt).max(0.0);

    let profile = RingProfileParams {
        w_roof,
        y_crown,
        y_roof,
        w_belt,
        y_belt,
        w_max,
        y_max,
        w_rock,
        y_rock,
        w_norm,
        dy_g,
    };
    let half = build_half_profile(&profile);

    let nose_prox = smoothstep(1.85, 2.21, z);
    let rear_prox = smoothstep(-1.85, -2.20, z);
    let cowl_bow = (-((z - 0.86) / 0.35).powi(2)).exp() * 0.065;

    let mut ring = [[0.0f32; 3]; RING_N];
    for (k, slot) in ring.iter_mut().enumerate() {
        let is_left = k > 12;
        let hi = if is_left { RING_N - k } else { k };
        let [hx, hy] = half[hi];
        let mut x = if is_left { -hx } else { hx };
        let mut y = hy;
        let h_norm = ((y - y_rock) / (y_belt - y_rock).max(0.22)).clamp(0.0, 1.0);
        let x_ratio = hx / w_max.max(0.2);
        let pz = z + nose_prox * (0.028 * (h_norm - 0.45) - 0.014 * x_ratio * x_ratio)
            - rear_prox * (0.022 * (h_norm * PI).sin())
            - cowl_bow * (hx / 0.85).powi(2);

        if hi >= 8 {
            for z_ax in [WHEEL_FRONT_Z, WHEEL_REAR_Z] {
                let dz = pz - z_ax;
                if dz.abs() < ARCH_RADIUS {
                    let y_arch = WHEEL_AXLE_Y + (ARCH_RADIUS * ARCH_RADIUS - dz * dz).sqrt();
                    if y < y_arch {
                        let depth = ((y_arch - y) / 0.25).min(1.0);
                        y = y_arch;
                        x *= 1.0 - 0.045 * depth;
                    }
                }
            }
        }
        *slot = [x, y, pz];
    }
    ring
}

struct RingProfileParams {
    w_roof: f32,
    y_crown: f32,
    y_roof: f32,
    w_belt: f32,
    y_belt: f32,
    w_max: f32,
    y_max: f32,
    w_rock: f32,
    y_rock: f32,
    w_norm: f32,
    dy_g: f32,
}

fn build_half_profile(p: &RingProfileParams) -> [[f32; 2]; 13] {
    let mut half = [[0.0f32; 2]; 13];
    half[0] = [0.0, p.y_crown];
    for (idx, u) in [(1, 0.36f32), (2, 0.72)] {
        half[idx] = [
            p.w_roof * u,
            p.y_roof + (p.y_crown - p.y_roof) * (u * PI * 0.5).cos(),
        ];
    }
    half[3] = [p.w_roof, p.y_roof];
    for (idx, u) in [(4, 0.35f32), (5, 0.70)] {
        let bow = (u * PI).sin() * if p.dy_g > 0.08 { 0.022 } else { 0.015 } * p.w_norm;
        half[idx] = [
            p.w_roof + (p.w_belt - p.w_roof) * u + bow,
            p.y_roof + (p.y_belt - p.y_roof) * u + bow * 0.55,
        ];
    }
    half[6] = [p.w_belt, p.y_belt];
    for (idx, u) in [(7, 0.38f32), (8, 0.74)] {
        let bulge = (u * PI).sin() * 0.018 * p.w_norm;
        half[idx] = [
            p.w_belt + (p.w_max - p.w_belt) * u.powf(0.72) + bulge,
            p.y_belt + (p.y_max - p.y_belt) * u,
        ];
    }
    half[9] = [p.w_max, p.y_max];
    for (idx, u) in [(10, 0.42f32), (11, 0.78)] {
        half[idx] = [
            p.w_max + (p.w_rock - p.w_max) * u.powf(1.35),
            p.y_max + (p.y_rock - p.y_max) * u,
        ];
    }
    half[12] = [p.w_rock, p.y_rock];
    half
}

fn compute_grid_normals(grid: &[[[f32; 3]; RING_N]]) -> Vec<[f32; 3]> {
    let n_s = grid.len();
    let mut acc = vec![[0.0f32; 3]; n_s * RING_N];
    for si in 0..(n_s - 1) {
        for k in 0..RING_N {
            if k == 12 {
                continue;
            }
            let kn = (k + 1) % RING_N;
            let i0 = si * RING_N + k;
            let i1 = si * RING_N + kn;
            let i2 = (si + 1) * RING_N + kn;
            let i3 = (si + 1) * RING_N + k;
            let (p0, p1, p2, p3) = (grid[si][k], grid[si][kn], grid[si + 1][kn], grid[si + 1][k]);
            for (ia, ib, ic, a, b, c) in [(i0, i1, i2, p0, p1, p2), (i0, i2, i3, p0, p2, p3)] {
                let w = cross3(sub3(b, a), sub3(c, a));
                for vi in [ia, ib, ic] {
                    acc[vi] = add3(acc[vi], w);
                }
            }
        }
    }
    acc.into_iter().map(normalize3).collect()
}

fn get_or_push_grid_vert(
    b: &mut MeshBuilder,
    grid: &[[[f32; 3]; RING_N]],
    norms: &[[f32; 3]],
    cache: &mut [u32],
    si: usize,
    k: usize,
) -> u32 {
    let gi = si * RING_N + k;
    if cache[gi] == u32::MAX {
        cache[gi] = b.push_vert(grid[si][k], norms[gi], MAT_BODY, 0);
    }
    cache[gi]
}

fn cap_end_cushion(
    b: &mut MeshBuilder,
    ring: &[[f32; 3]; RING_N],
    z_dir: f32,
    end_tris: &mut Vec<Tri3>,
    all_tris: &mut Vec<Tri3>,
) {
    let mut mid = [[0.0f32; 3]; 13];
    for (hi, slot) in mid.iter_mut().enumerate() {
        let pr = ring[hi];
        let pl = if hi == 0 { pr } else { ring[RING_N - hi] };
        *slot = [
            0.0,
            (pr[1] + pl[1]) * 0.5,
            (pr[2] + pl[2]) * 0.5 + z_dir * 0.011,
        ];
    }
    let cap_n = [0.0, 0.05, z_dir];
    let mut r_ids = [0u32; 13];
    let mut m_ids = [0u32; 13];
    let mut l_ids = [0u32; 13];
    for hi in 0..=12 {
        let pr = ring[hi];
        let pl = if hi == 0 { pr } else { ring[RING_N - hi] };
        r_ids[hi] = b.push_vert(pr, normalize3([pr[0] * 0.35, 0.05, z_dir]), MAT_BODY, 0);
        m_ids[hi] = b.push_vert(mid[hi], cap_n, MAT_BODY, 0);
        l_ids[hi] = if hi == 0 {
            r_ids[0]
        } else {
            b.push_vert(pl, normalize3([pl[0] * 0.35, 0.05, z_dir]), MAT_BODY, 0)
        };
    }
    for hi in 0..12 {
        let (r0, r1) = (ring[hi], ring[hi + 1]);
        let l0 = if hi == 0 { ring[0] } else { ring[RING_N - hi] };
        let l1 = ring[RING_N - (hi + 1)];
        let (m0, m1) = (mid[hi], mid[hi + 1]);
        if z_dir > 0.0 {
            b.mesh.indices.extend_from_slice(&[
                m_ids[hi],
                m_ids[hi + 1],
                r_ids[hi + 1],
                m_ids[hi],
                r_ids[hi + 1],
                r_ids[hi],
                l_ids[hi],
                l_ids[hi + 1],
                m_ids[hi + 1],
                l_ids[hi],
                m_ids[hi + 1],
                m_ids[hi],
            ]);
            for t in [[m0, m1, r1], [m0, r1, r0], [l0, l1, m1], [l0, m1, m0]] {
                end_tris.push(t);
                all_tris.push(t);
            }
        } else {
            b.mesh.indices.extend_from_slice(&[
                r_ids[hi],
                r_ids[hi + 1],
                m_ids[hi + 1],
                r_ids[hi],
                m_ids[hi + 1],
                m_ids[hi],
                m_ids[hi],
                m_ids[hi + 1],
                l_ids[hi + 1],
                m_ids[hi],
                l_ids[hi + 1],
                l_ids[hi],
            ]);
            for t in [[r0, r1, m1], [r0, m1, m0], [m0, m1, l1], [m0, l1, l0]] {
                end_tris.push(t);
                all_tris.push(t);
            }
        }
    }
}

fn add_wheel_well_tubs_and_lips(b: &mut MeshBuilder) {
    for (wx, z_ax) in [
        (-WHEEL_TRACK_X, WHEEL_FRONT_Z),
        (WHEEL_TRACK_X, WHEEL_FRONT_Z),
        (-WHEEL_TRACK_X, WHEEL_REAR_Z),
        (WHEEL_TRACK_X, WHEEL_REAR_Z),
    ] {
        let s: f32 = if wx < 0.0 { -1.0 } else { 1.0 };
        let x_out = s * 0.865;
        let x_in = s * 0.54;
        let segs = 16usize;
        let r = ARCH_RADIUS - 0.008;
        let mut out_ring = Vec::with_capacity(segs + 1);
        let mut in_ring = Vec::with_capacity(segs + 1);
        let mut disc_ring = Vec::with_capacity(segs + 1);
        for i in 0..=segs {
            let a = -0.14 + (i as f32 / segs as f32) * (PI + 0.28);
            let (sa, ca) = a.sin_cos();
            let n_inward = [0.0, -sa, -ca];
            let py = WHEEL_AXLE_Y + sa * r;
            let pz = z_ax + ca * r;
            out_ring.push(b.push_vert([x_out, py, pz], n_inward, MAT_TRIM_DARK, 0));
            in_ring.push(b.push_vert([x_in, py, pz], n_inward, MAT_TRIM_DARK, 0));
            disc_ring.push(b.push_vert([x_in, py, pz], [s, 0.0, 0.0], MAT_TRIM_DARK, 0));
        }
        let disc_ctr = b.push_vert([x_in, WHEEL_AXLE_Y, z_ax], [s, 0.0, 0.0], MAT_TRIM_DARK, 0);
        for i in 0..segs {
            if s > 0.0 {
                b.mesh.indices.extend_from_slice(&[
                    out_ring[i],
                    in_ring[i],
                    in_ring[i + 1],
                    out_ring[i],
                    in_ring[i + 1],
                    out_ring[i + 1],
                    disc_ctr,
                    disc_ring[i + 1],
                    disc_ring[i],
                ]);
            } else {
                b.mesh.indices.extend_from_slice(&[
                    out_ring[i],
                    in_ring[i + 1],
                    in_ring[i],
                    out_ring[i],
                    out_ring[i + 1],
                    in_ring[i + 1],
                    disc_ctr,
                    disc_ring[i],
                    disc_ring[i + 1],
                ]);
            }
        }
        let mut lip_pts = Vec::with_capacity(15);
        for i in 0..=14 {
            let a = -0.05 + (i as f32 / 14.0) * (PI + 0.10);
            let r_lip = ARCH_RADIUS + 0.003;
            let taper = 0.875 + 0.022 * a.sin();
            lip_pts.push([
                s * taper,
                WHEEL_AXLE_Y + a.sin() * r_lip,
                z_ax + a.cos() * r_lip,
            ]);
        }
        b.add_tube_3d(&lip_pts, |_| 0.011, 3, MAT_BODY, 0, false);
    }
}

fn add_roof_spoiler_edge_and_mirrors(b: &mut MeshBuilder) {
    let spoiler_pts = [
        [-0.48, 1.318, -1.645],
        [-0.26, 1.334, -1.662],
        [0.0, 1.338, -1.668],
        [0.26, 1.334, -1.662],
        [0.48, 1.318, -1.645],
    ];
    b.add_tube_3d(&spoiler_pts, |_| 0.0045, 4, MAT_BODY, 0, false);

    // Sculpted door-mounted wing mirrors (smooth ellipsoid shells with shared vertex normals).
    for s in [-1.0f32, 1.0] {
        b.add_tube_3d(
            &[[s * 0.805, 0.900, 0.575], [s * 0.885, 0.955, 0.535]],
            |_| 0.018,
            5,
            MAT_TRIM_DARK,
            0,
            false,
        );
        let (cx, cy, cz) = (s * 0.955, 0.978, 0.505);
        let (u_seg, v_seg) = (8usize, 4usize);
        let mut verts = Vec::with_capacity((u_seg + 1) * (v_seg + 1));
        for i in 0..=u_seg {
            let th = (i as f32 / u_seg as f32) * PI * 2.0;
            for j in 0..=v_seg {
                let ph = (j as f32 / v_seg as f32) * PI - PI * 0.5;
                let (sp, cp) = ph.sin_cos();
                let (st, ct) = th.sin_cos();
                let lx = ct * cp * 0.088;
                let ly = sp * 0.052;
                let lz = st * cp * 0.068 - lx * s * 0.35;
                let n = normalize3([ct * cp / 0.088, sp / 0.052, st * cp / 0.068]);
                verts.push(b.push_vert([cx + lx, cy + ly, cz + lz], n, MAT_BODY, 0));
            }
        }
        let stride = v_seg + 1;
        for i in 0..u_seg {
            for j in 0..v_seg {
                let a = verts[i * stride + j];
                let bv = verts[(i + 1) * stride + j];
                let c = verts[(i + 1) * stride + j + 1];
                let d = verts[i * stride + j + 1];
                b.mesh.indices.extend_from_slice(&[a, c, bv, a, d, c]);
            }
        }
    }
}
