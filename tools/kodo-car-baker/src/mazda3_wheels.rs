// SPDX-License-Identifier: GPL-3.0-or-later
//! 18" 10-spoke sculpted alloy wheels and 215/45R18 tires for `mazda3-bm-hatch` (`wheel_id = 1..=4`).

use crate::glcar_write::{MAT_METAL_ACCENT, MAT_TRIM_DARK};
use crate::mazda3_mesh::{WHEEL_AXLE_Y, WHEEL_FRONT_Z, WHEEL_REAR_Z, WHEEL_TRACK_X};
use crate::mesh_builder::MeshBuilder;
use std::f32::consts::PI;

pub fn add_four_wheels(b: &mut MeshBuilder) {
    let centers = [
        [-WHEEL_TRACK_X, WHEEL_AXLE_Y, WHEEL_FRONT_Z], // 1: wheel_fl
        [WHEEL_TRACK_X, WHEEL_AXLE_Y, WHEEL_FRONT_Z],  // 2: wheel_fr
        [-WHEEL_TRACK_X, WHEEL_AXLE_Y, WHEEL_REAR_Z],  // 3: wheel_rl
        [WHEEL_TRACK_X, WHEEL_AXLE_Y, WHEEL_REAR_Z],   // 4: wheel_rr
    ];
    for (w_idx, wc) in centers.into_iter().enumerate() {
        let whl_id = (w_idx + 1) as u8;
        add_single_wheel(b, wc, whl_id);
    }
}

fn add_single_wheel(b: &mut MeshBuilder, wc: [f32; 3], whl_id: u8) {
    let r_tire = 0.324f32;
    let r_rim = 0.232f32;
    let half_t = 0.104f32;
    let rad_segs = 20usize;
    let s: f32 = if wc[0] < 0.0 { -1.0 } else { 1.0 };

    // 1. Machined alloy rim lip band (2 shared rings).
    let rim_prof = [(half_t * 0.86, r_rim), (half_t * 0.98, r_rim + 0.012)];
    push_revolved_profile(b, wc, &rim_prof, rad_segs, s, MAT_METAL_ACCENT, whl_id);

    // 2. Smoothly revolved rounded 215/45R18 tire carcass (7 shared rings).
    let tire_prof = [
        (half_t * 0.98, r_rim + 0.012),
        (half_t * 1.02, r_rim + 0.032),
        (half_t * 0.96, r_tire - 0.014),
        (half_t * 0.78, r_tire),
        (-half_t * 0.78, r_tire),
        (-half_t * 0.96, r_tire - 0.014),
        (-half_t * 0.92, r_rim + 0.010),
    ];
    push_revolved_profile(b, wc, &tire_prof, rad_segs, s, MAT_TRIM_DARK, whl_id);

    // 3. Recessed brake rotor inner disc.
    let x_disc = wc[0] + s * (half_t * 0.22);
    push_wheel_disc(
        b,
        [x_disc, wc[1], wc[2]],
        r_rim,
        rad_segs,
        s,
        MAT_TRIM_DARK,
        whl_id,
    );

    // 4. Concave 5-lug dish bowl (4 shared rings) + center bore + 5 lug-nut pockets.
    let bowl_prof = [
        (half_t * 0.50, 0.032f32),
        (half_t * 0.56, 0.044),
        (half_t * 0.62, 0.072),
        (half_t * 0.66, 0.088),
    ];
    let bowl_segs = 14usize;
    let mut bowl_rows: Vec<Vec<u32>> = Vec::with_capacity(bowl_prof.len());
    for &(bx, br) in &bowl_prof {
        let mut row = Vec::with_capacity(bowl_segs);
        for k in 0..bowl_segs {
            let a = (k as f32 / bowl_segs as f32) * PI * 2.0;
            let (sa, ca) = a.sin_cos();
            let n = [s * 0.88, -sa * 0.45, -ca * 0.45];
            row.push(b.push_vert(
                [wc[0] + bx * s, wc[1] + br * sa, wc[2] + br * ca],
                n,
                MAT_METAL_ACCENT,
                whl_id,
            ));
        }
        bowl_rows.push(row);
    }
    for w in bowl_rows.windows(2) {
        push_closed_band(b, &w[0], &w[1], s > 0.0);
    }
    push_wheel_disc(
        b,
        [wc[0] + s * (half_t * 0.49), wc[1], wc[2]],
        0.032,
        10,
        s,
        MAT_TRIM_DARK,
        whl_id,
    );

    for l in 0..5 {
        let la = (l as f32 / 5.0) * PI * 2.0 + PI / 10.0;
        let lcy = wc[1] + la.sin() * 0.056;
        let lcz = wc[2] + la.cos() * 0.056;
        push_wheel_disc(
            b,
            [wc[0] + s * (half_t * 0.597), lcy, lcz],
            0.013,
            5,
            s,
            MAT_TRIM_DARK,
            whl_id,
        );
    }

    // 5. 10 evenly spaced broad sculpted ridge spokes (indexed 3-station V-ridge per spoke).
    add_ten_sculpted_spokes(b, wc, half_t, s, whl_id);
}

fn push_revolved_profile(
    b: &mut MeshBuilder,
    wc: [f32; 3],
    prof: &[(f32, f32)],
    rad_segs: usize,
    s: f32,
    mat_id: u8,
    whl_id: u8,
) {
    let mut rows: Vec<Vec<u32>> = Vec::with_capacity(prof.len());
    for i in 0..prof.len() {
        let prev = prof[i.saturating_sub(1)];
        let next = prof[(i + 1).min(prof.len() - 1)];
        let dx = (next.0 - prev.0) * s;
        let dr = next.1 - prev.1;
        let pl = (dx * dx + dr * dr).sqrt().max(1e-6);
        let nx_p = (dr / pl) * s;
        let nr_p = -(dx / pl) * s;
        let (x_loc, r_loc) = prof[i];
        let mut row = Vec::with_capacity(rad_segs);
        for k in 0..rad_segs {
            let a = (k as f32 / rad_segs as f32) * PI * 2.0;
            let (sa, ca) = a.sin_cos();
            let n = [nx_p, nr_p * sa, nr_p * ca];
            row.push(b.push_vert(
                [wc[0] + x_loc * s, wc[1] + r_loc * sa, wc[2] + r_loc * ca],
                n,
                mat_id,
                whl_id,
            ));
        }
        rows.push(row);
    }
    for w in rows.windows(2) {
        push_closed_band(b, &w[0], &w[1], s > 0.0);
    }
}

fn add_ten_sculpted_spokes(b: &mut MeshBuilder, wc: [f32; 3], half_t: f32, s: f32, whl_id: u8) {
    let stations = [
        (0.078f32, 0.148f32, half_t * 0.70, half_t * 0.57),
        (0.148, 0.088, half_t * 0.84, half_t * 0.71),
        (0.230, 0.092, half_t * 0.90, half_t * 0.78),
    ];
    let w_pt =
        |r: f32, a: f32, x_off: f32| [wc[0] + s * x_off, wc[1] + a.sin() * r, wc[2] + a.cos() * r];
    for sp in 0..10 {
        let a0 = (sp as f32 / 10.0) * PI * 2.0;
        let (sa, ca) = a0.sin_cos();
        // Tangential unit vector perpendicular to spoke radius in (Y, Z) plane.
        let (ty, tz) = (ca, -sa);
        let n_left = [s * 0.76, -ty * 0.65, -tz * 0.65];
        let n_right = [s * 0.76, ty * 0.65, tz * 0.65];
        let mut lb = [0u32; 3];
        let mut l_edge = [0u32; 3];
        let mut c_left = [0u32; 3];
        let mut c_right = [0u32; 3];
        let mut r_edge = [0u32; 3];
        let mut rb = [0u32; 3];
        for (i, &(r, ha, xr, xs)) in stations.iter().enumerate() {
            lb[i] = b.push_vert(
                w_pt(r, a0 - ha * 0.92, xs - 0.018),
                [0.0, -ty, -tz],
                MAT_METAL_ACCENT,
                whl_id,
            );
            l_edge[i] = b.push_vert(w_pt(r, a0 - ha, xs), n_left, MAT_METAL_ACCENT, whl_id);
            c_left[i] = b.push_vert(w_pt(r, a0, xr), n_left, MAT_METAL_ACCENT, whl_id);
            c_right[i] = b.push_vert(w_pt(r, a0, xr), n_right, MAT_METAL_ACCENT, whl_id);
            r_edge[i] = b.push_vert(w_pt(r, a0 + ha, xs), n_right, MAT_METAL_ACCENT, whl_id);
            rb[i] = b.push_vert(
                w_pt(r, a0 + ha * 0.92, xs - 0.018),
                [0.0, ty, tz],
                MAT_METAL_ACCENT,
                whl_id,
            );
        }
        for st in 0..2 {
            let pairs = [
                (l_edge[st], c_left[st], c_left[st + 1], l_edge[st + 1]),
                (c_right[st], r_edge[st], r_edge[st + 1], c_right[st + 1]),
                (lb[st], l_edge[st], l_edge[st + 1], lb[st + 1]),
                (r_edge[st], rb[st], rb[st + 1], r_edge[st + 1]),
            ];
            for (q0, q1, q2, q3) in pairs {
                if s > 0.0 {
                    b.mesh.indices.extend_from_slice(&[q0, q1, q2, q0, q2, q3]);
                } else {
                    b.mesh.indices.extend_from_slice(&[q0, q3, q2, q0, q2, q1]);
                }
            }
        }
    }
}

fn push_closed_band(b: &mut MeshBuilder, row0: &[u32], row1: &[u32], pos_side: bool) {
    let n = row0.len();
    for k in 0..n {
        let kn = (k + 1) % n;
        if pos_side {
            b.mesh
                .indices
                .extend_from_slice(&[row0[k], row1[k], row1[kn], row0[k], row1[kn], row0[kn]]);
        } else {
            b.mesh
                .indices
                .extend_from_slice(&[row0[k], row1[kn], row1[k], row0[k], row0[kn], row1[kn]]);
        }
    }
}

fn push_wheel_disc(
    b: &mut MeshBuilder,
    center: [f32; 3],
    radius: f32,
    segs: usize,
    s: f32,
    mat_id: u8,
    whl_id: u8,
) {
    let ctr = b.push_vert(center, [s, 0.0, 0.0], mat_id, whl_id);
    let mut ring = Vec::with_capacity(segs);
    for k in 0..segs {
        let a = (k as f32 / segs as f32) * PI * 2.0;
        ring.push(b.push_vert(
            [
                center[0],
                center[1] + radius * a.sin(),
                center[2] + radius * a.cos(),
            ],
            [s, 0.0, 0.0],
            mat_id,
            whl_id,
        ));
    }
    for k in 0..segs {
        let kn = (k + 1) % segs;
        if s > 0.0 {
            b.mesh.indices.extend_from_slice(&[ctr, ring[k], ring[kn]]);
        } else {
            b.mesh.indices.extend_from_slice(&[ctr, ring[kn], ring[k]]);
        }
    }
}
