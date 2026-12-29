// SPDX-License-Identifier: GPL-3.0-or-later
//! 18" 10-spoke wheels, front fascia (grille, Signature Wing, Bi-Xenon headlamps, fog pods),
//! rear lighting (3-part LED taillights, CHMSL, exhaust tips), and default manifest generator.

use crate::glcar_write::{
    BakedMesh, MAT_LAMP_AMBER_MARKER, MAT_LAMP_CHMSL, MAT_LAMP_FOG, MAT_LAMP_HEAD_LENS,
    MAT_LAMP_HEADLIGHT, MAT_LAMP_REVERSE, MAT_LAMP_TAIL_HOUSING, MAT_LAMP_TAILLIGHT,
    MAT_METAL_ACCENT, MAT_TRIM_DARK,
};
use crate::math::sample_cubic_3d;
use crate::mazda3_glass::add_greenhouse_and_creases;
use crate::mazda3_mesh::build_body_shell;
use crate::mazda3_wheels::add_four_wheels;
use crate::mesh_builder::{BodySurface, MeshBuilder};
use std::f32::consts::PI;

pub struct DefaultMazda3Output {
    pub mesh: BakedMesh,
    pub manifest_toml: String,
}

pub fn build_default_mazda3() -> DefaultMazda3Output {
    let mut b = MeshBuilder::new();
    let surf = build_body_shell(&mut b);
    add_greenhouse_and_creases(&mut b, &surf);
    add_four_wheels(&mut b);
    add_front_grille_and_wing(&mut b, &surf);
    let (front_l, front_r, fog_l, fog_r) = add_front_headlamps_and_fogs(&mut b, &surf);
    let (rear_l, rear_r, chmsl) = add_rear_end(&mut b, &surf);

    let manifest_toml =
        format_mazda3_manifest([front_l, front_r, rear_l, rear_r, fog_l, fog_r, chmsl]);
    DefaultMazda3Output {
        mesh: b.mesh,
        manifest_toml,
    }
}

fn add_front_grille_and_wing(b: &mut MeshBuilder, surf: &BodySurface) {
    let fp3 = |x: f32, y: f32, dz: f32| [x, y, surf.raycast_z(x, y, 1.0) + dz];
    let f_wrap = |th: f32, y: f32, off: f32| surf.raycast_radial(th, y, 1.0, 1.32, off);

    // Deep 5-point shield grille pocket + 5 horizontal slats + lower chin intake.
    let mut g_ring = sample_cubic_3d(
        fp3(-0.435, 0.618, 0.004),
        fp3(-0.19, 0.640, 0.004),
        fp3(0.19, 0.640, 0.004),
        fp3(0.435, 0.618, 0.004),
        6,
    );
    g_ring.extend_from_slice(
        &sample_cubic_3d(
            fp3(0.435, 0.618, 0.004),
            fp3(0.388, 0.495, 0.004),
            fp3(0.320, 0.348, 0.004),
            fp3(0.245, 0.305, 0.004),
            5,
        )[1..],
    );
    g_ring.extend_from_slice(
        &sample_cubic_3d(
            fp3(0.245, 0.305, 0.004),
            fp3(0.110, 0.282, 0.004),
            fp3(0.035, 0.268, 0.004),
            fp3(0.0, 0.266, 0.004),
            3,
        )[1..],
    );
    g_ring.extend_from_slice(
        &sample_cubic_3d(
            fp3(0.0, 0.266, 0.004),
            fp3(-0.035, 0.268, 0.004),
            fp3(-0.110, 0.282, 0.004),
            fp3(-0.245, 0.305, 0.004),
            3,
        )[1..],
    );
    g_ring.extend_from_slice(
        &sample_cubic_3d(
            fp3(-0.245, 0.305, 0.004),
            fp3(-0.320, 0.348, 0.004),
            fp3(-0.388, 0.495, 0.004),
            fp3(-0.435, 0.618, 0.004),
            5,
        )[1..],
    );
    let g_ctr = fp3(0.0, 0.46, 0.004);
    for w in g_ring.windows(2) {
        b.push_flat_tri(g_ctr, w[1], w[0], MAT_TRIM_DARK, 0);
    }
    for (sy, sw) in [
        (0.585, 0.400),
        (0.520, 0.370),
        (0.455, 0.335),
        (0.390, 0.292),
        (0.330, 0.238),
    ] {
        let slat: Vec<[f32; 3]> = (0..=5).map(|i| fp32_slat(&fp3, sw, sy, i, 5)).collect();
        b.add_tube_3d(&slat, |_| 0.0042, 3, MAT_TRIM_DARK, 0, false);
    }
    b.push_flat_quad(
        fp3(-0.34, 0.246, 0.004),
        fp3(0.34, 0.246, 0.004),
        fp3(0.31, 0.200, 0.004),
        fp3(-0.31, 0.200, 0.004),
        MAT_TRIM_DARK,
        0,
    );

    // Chiseled brushed-chrome Signature Wing kicking into headlamps.
    let mut wing = vec![
        f_wrap(-0.68, 0.620, 0.011),
        f_wrap(-0.56, 0.612, 0.011),
        fp3(-0.440, 0.612, 0.011),
    ];
    wing.extend_from_slice(
        &sample_cubic_3d(
            fp3(-0.440, 0.612, 0.011),
            fp3(-0.392, 0.488, 0.011),
            fp3(-0.324, 0.344, 0.011),
            fp3(-0.248, 0.300, 0.011),
            5,
        )[1..],
    );
    wing.extend_from_slice(
        &sample_cubic_3d(
            fp3(-0.248, 0.300, 0.011),
            fp3(-0.105, 0.278, 0.011),
            fp3(0.105, 0.278, 0.011),
            fp3(0.248, 0.300, 0.011),
            5,
        )[1..],
    );
    wing.extend_from_slice(
        &sample_cubic_3d(
            fp3(0.248, 0.300, 0.011),
            fp3(0.324, 0.344, 0.011),
            fp3(0.392, 0.488, 0.011),
            fp3(0.440, 0.612, 0.011),
            5,
        )[1..],
    );
    wing.push(f_wrap(0.56, 0.612, 0.011));
    wing.push(f_wrap(0.68, 0.620, 0.011));
    b.add_tube_3d(
        &wing,
        |t| {
            if !(0.12..=0.88).contains(&t) {
                0.0075
            } else {
                0.0115
            }
        },
        5,
        MAT_METAL_ACCENT,
        0,
        false,
    );

    add_3d_emblem(b, surf, 0.558, 0.082, 0.068, 1.0);
}

fn add_front_headlamps_and_fogs(
    b: &mut MeshBuilder,
    surf: &BodySurface,
) -> ([f32; 3], [f32; 3], [f32; 3], [f32; 3]) {
    let f_wrap = |th: f32, y: f32, off: f32| surf.raycast_radial(th, y, 1.0, 1.32, off);
    let mut front_anchors = [[0.0f32; 3]; 2];
    let mut fog_anchors = [[0.0f32; 3]; 2];
    for (idx, s) in [-1.0f32, 1.0].into_iter().enumerate() {
        let hl_top = [
            f_wrap(s * 0.48, 0.618, 0.005),
            f_wrap(s * 0.64, 0.652, 0.005),
            f_wrap(s * 0.82, 0.684, 0.005),
            f_wrap(s * 1.00, 0.712, 0.005),
            f_wrap(s * 1.16, 0.728, 0.005),
        ];
        let hl_bot = [
            f_wrap(s * 0.50, 0.588, 0.005),
            f_wrap(s * 0.68, 0.576, 0.005),
            f_wrap(s * 0.86, 0.594, 0.005),
            f_wrap(s * 1.04, 0.642, 0.005),
            f_wrap(s * 1.16, 0.728, 0.005),
        ];
        for i in 0..3 {
            if s > 0.0 {
                b.push_flat_quad(
                    hl_top[i],
                    hl_top[i + 1],
                    hl_bot[i + 1],
                    hl_bot[i],
                    MAT_LAMP_HEAD_LENS,
                    0,
                );
            } else {
                b.push_flat_quad(
                    hl_top[i],
                    hl_bot[i],
                    hl_bot[i + 1],
                    hl_top[i + 1],
                    MAT_LAMP_HEAD_LENS,
                    0,
                );
            }
        }
        // Tapered fender tip is a single non-degenerate triangle (hl_top[4] == hl_bot[4]).
        if s > 0.0 {
            b.push_flat_tri(hl_top[3], hl_top[4], hl_bot[3], MAT_LAMP_HEAD_LENS, 0);
        } else {
            b.push_flat_tri(hl_top[3], hl_bot[3], hl_top[4], MAT_LAMP_HEAD_LENS, 0);
        }
        b.add_tube_3d(
            &[
                f_wrap(s * 0.52, 0.592, 0.009),
                f_wrap(s * 0.70, 0.582, 0.009),
                f_wrap(s * 0.88, 0.602, 0.009),
                f_wrap(s * 1.04, 0.650, 0.009),
            ],
            |_| 0.0055,
            4,
            MAT_METAL_ACCENT,
            0,
            false,
        );
        b.add_tube_3d(
            &[
                f_wrap(s * 1.02, 0.678, 0.008),
                f_wrap(s * 1.13, 0.716, 0.008),
            ],
            |_| 0.011,
            4,
            MAT_LAMP_AMBER_MARKER,
            0,
            false,
        );
        b.add_tube_3d(
            &[
                f_wrap(s * 0.52, 0.606, 0.007),
                f_wrap(s * 0.60, 0.602, 0.007),
                f_wrap(s * 0.68, 0.596, 0.007),
                f_wrap(s * 0.82, 0.622, 0.007),
                f_wrap(s * 0.95, 0.664, 0.007),
            ],
            |_| 0.0068,
            4,
            MAT_LAMP_HEADLIGHT,
            0,
            false,
        );

        let (p_th, p_y) = (s * 0.73, 0.630);
        front_anchors[idx] = f_wrap(p_th, p_y, 0.008);
        let halo: Vec<[f32; 3]> = (0..=14)
            .map(|i| {
                let a = (PI * 0.5 + 0.45) + (i as f32 / 14.0) * (PI * 2.0 - 0.90);
                f_wrap(p_th + a.cos() * 0.056, p_y + a.sin() * 0.046, 0.008)
            })
            .collect();
        b.add_tube_3d(&halo, |_| 0.0072, 4, MAT_LAMP_HEADLIGHT, 0, false);
        b.add_tube_3d(
            &[f_wrap(p_th, p_y, 0.004), f_wrap(p_th, p_y, 0.009)],
            |_| 0.021,
            6,
            MAT_LAMP_HEADLIGHT,
            0,
            false,
        );

        // Lower fog pod + turn chrome bar + circular fog projector.
        let (fb0, fb1, fb2, fb3) = (
            f_wrap(s * 0.56, 0.420, 0.005),
            f_wrap(s * 0.86, 0.435, 0.005),
            f_wrap(s * 0.94, 0.285, 0.005),
            f_wrap(s * 0.64, 0.280, 0.005),
        );
        if s > 0.0 {
            b.push_flat_quad(fb0, fb1, fb2, fb3, MAT_TRIM_DARK, 0);
        } else {
            b.push_flat_quad(fb0, fb3, fb2, fb1, MAT_TRIM_DARK, 0);
        }
        b.add_tube_3d(
            &[
                f_wrap(s * 0.62, 0.405, 0.009),
                f_wrap(s * 0.79, 0.415, 0.009),
            ],
            |_| 0.007,
            4,
            MAT_METAL_ACCENT,
            0,
            false,
        );
        let (f_th, f_y) = (s * 0.74, 0.335);
        fog_anchors[idx] = f_wrap(f_th, f_y, 0.011);
        let f_ring: Vec<[f32; 3]> = (0..10)
            .map(|i| {
                let a = (i as f32 / 10.0) * PI * 2.0;
                f_wrap(f_th + a.cos() * 0.036, f_y + a.sin() * 0.028, 0.010)
            })
            .collect();
        b.add_tube_3d(&f_ring, |_| 0.005, 4, MAT_METAL_ACCENT, 0, true);
        b.add_tube_3d(
            &[f_wrap(f_th, f_y, 0.006), f_wrap(f_th, f_y, 0.013)],
            |_| 0.022,
            6,
            MAT_LAMP_FOG,
            0,
            false,
        );
    }

    (
        front_anchors[0],
        front_anchors[1],
        fog_anchors[0],
        fog_anchors[1],
    )
}

fn add_rear_end(b: &mut MeshBuilder, surf: &BodySurface) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let rp3 = |x: f32, y: f32, dz: f32| [x, y, surf.raycast_z(x, y, -1.0) - dz];
    let r_wrap = |th: f32, y: f32, off: f32| surf.raycast_radial(th, y, -1.0, -1.36, off);

    add_3d_emblem(b, surf, 0.968, 0.070, 0.058, -1.0);
    b.add_tube_3d(
        &[rp3(-0.02, 1.055, 0.012), rp3(-0.24, 1.085, 0.012)],
        |_| 0.006,
        4,
        MAT_TRIM_DARK,
        0,
        false,
    );
    b.push_flat_quad(
        rp3(-0.25, 0.845, 0.005),
        rp3(0.25, 0.845, 0.005),
        rp3(0.21, 0.655, 0.005),
        rp3(-0.21, 0.655, 0.005),
        MAT_TRIM_DARK,
        0,
    );

    let mut rear_anchors = [[0.0f32; 3]; 2];
    for (idx, s) in [-1.0f32, 1.0].into_iter().enumerate() {
        let tl_top = [
            r_wrap(s * 0.30, 0.922, 0.005),
            r_wrap(s * 0.58, 0.962, 0.005),
            r_wrap(s * 0.80, 0.980, 0.005),
            r_wrap(s * 1.00, 0.972, 0.005),
            r_wrap(s * 1.16, 0.955, 0.005),
        ];
        let tl_bot = [
            r_wrap(s * 0.38, 0.872, 0.005),
            r_wrap(s * 0.62, 0.862, 0.005),
            r_wrap(s * 0.82, 0.868, 0.005),
            r_wrap(s * 1.00, 0.892, 0.005),
            r_wrap(s * 1.16, 0.955, 0.005),
        ];
        for i in 0..3 {
            if s > 0.0 {
                b.push_flat_quad(
                    tl_top[i],
                    tl_bot[i],
                    tl_bot[i + 1],
                    tl_top[i + 1],
                    MAT_LAMP_TAIL_HOUSING,
                    0,
                );
            } else {
                b.push_flat_quad(
                    tl_top[i],
                    tl_top[i + 1],
                    tl_bot[i + 1],
                    tl_bot[i],
                    MAT_LAMP_TAIL_HOUSING,
                    0,
                );
            }
        }
        // Tapered rear-quarter tip is a single triangle (tl_top[4] == tl_bot[4]).
        if s > 0.0 {
            b.push_flat_tri(tl_top[3], tl_bot[3], tl_top[4], MAT_LAMP_TAIL_HOUSING, 0);
        } else {
            b.push_flat_tri(tl_top[3], tl_top[4], tl_bot[3], MAT_LAMP_TAIL_HOUSING, 0);
        }
        let (rv0, rv1, rv2, rv3) = (
            r_wrap(s * 0.36, 0.916, 0.008),
            r_wrap(s * 0.60, 0.935, 0.008),
            r_wrap(s * 0.60, 0.884, 0.008),
            r_wrap(s * 0.41, 0.884, 0.008),
        );
        if s > 0.0 {
            b.push_flat_quad(rv0, rv3, rv2, rv1, MAT_LAMP_REVERSE, 0);
        } else {
            b.push_flat_quad(rv0, rv1, rv2, rv3, MAT_LAMP_REVERSE, 0);
        }

        // 3-part LED taillight: inner tapered blade, 308-deg open-top ring, outer fender eyebrow.
        let b_pts = [
            r_wrap(s * 0.30, 0.920, 0.011),
            r_wrap(s * 0.42, 0.934, 0.011),
            r_wrap(s * 0.52, 0.946, 0.012),
            r_wrap(s * 0.62, 0.956, 0.012),
        ];
        b.add_tube_3d(
            &b_pts,
            |t| 0.0068 + t * 0.0046,
            4,
            MAT_LAMP_TAILLIGHT,
            0,
            false,
        );

        let (r_th, r_y) = (s * 0.745, 0.922);
        rear_anchors[idx] = r_wrap(r_th, r_y, 0.013);
        let ring: Vec<[f32; 3]> = (0..=16)
            .map(|i| {
                let a = (PI * 0.5 + 0.45) + (i as f32 / 16.0) * (PI * 2.0 - 0.90);
                r_wrap(r_th + a.cos() * 0.064, r_y + a.sin() * 0.052, 0.013)
            })
            .collect();
        b.add_tube_3d(&ring, |_| 0.010, 4, MAT_LAMP_TAILLIGHT, 0, false);

        let o_pts = [
            r_wrap(s * 0.73, 0.976, 0.012),
            r_wrap(s * 0.86, 0.976, 0.012),
            r_wrap(s * 1.00, 0.968, 0.011),
            r_wrap(s * 1.12, 0.954, 0.009),
        ];
        b.add_tube_3d(&o_pts, |_| 0.0086, 4, MAT_LAMP_TAILLIGHT, 0, false);
        b.add_tube_3d(
            &[
                r_wrap(s * 0.64, 0.468, 0.010),
                r_wrap(s * 0.82, 0.478, 0.010),
            ],
            |_| 0.0095,
            4,
            MAT_LAMP_TAIL_HOUSING,
            0,
            false,
        );

        // Twin round brushed-chrome exhaust tips.
        let (ex_x, ex_y) = (s * 0.50, 0.288);
        let ex_z = surf.raycast_z(ex_x, ex_y, -1.0);
        let ex_ring: Vec<[f32; 3]> = (0..10)
            .map(|i| {
                let a = (i as f32 / 10.0) * PI * 2.0;
                [ex_x + a.cos() * 0.036, ex_y + a.sin() * 0.036, ex_z - 0.022]
            })
            .collect();
        b.add_tube_3d(&ex_ring, |_| 0.006, 4, MAT_METAL_ACCENT, 0, true);
        b.add_tube_3d(
            &[[ex_x, ex_y, ex_z + 0.03], [ex_x, ex_y, ex_z - 0.018]],
            |_| 0.031,
            8,
            MAT_TRIM_DARK,
            0,
            false,
        );
    }

    let chmsl = [0.0, 1.316, -1.690];
    b.add_tube_3d(
        &[[-0.22, 1.308, -1.678], chmsl, [0.22, 1.308, -1.678]],
        |_| 0.009,
        4,
        MAT_LAMP_CHMSL,
        0,
        false,
    );
    (rear_anchors[0], rear_anchors[1], chmsl)
}

fn add_3d_emblem(b: &mut MeshBuilder, surf: &BodySurface, cy: f32, rx: f32, ry: f32, z_dir: f32) {
    let z_center = surf.raycast_z(0.0, cy, z_dir) + z_dir * 0.012;
    let emb_pt = |x: f32, y: f32, dz_extra: f32| {
        [x, y, z_center - z_dir * (x * x * 0.28) + z_dir * dz_extra]
    };
    let oval: Vec<[f32; 3]> = (0..16)
        .map(|i| {
            let a = (i as f32 / 16.0) * PI * 2.0;
            let (sa, ca) = a.sin_cos();
            let x = ca * rx * if sa > 0.0 { 1.03 } else { 0.95 };
            emb_pt(x, cy + sa * ry, 0.0)
        })
        .collect();
    b.add_tube_3d(&oval, |_| 0.0044, 3, MAT_METAL_ACCENT, 0, true);

    let wp = |fx: f32, fy: f32| emb_pt(fx * rx, cy + fy * ry, 0.002);
    let mut wings = sample_cubic_3d(
        wp(-0.92, 0.36),
        wp(-0.54, 0.62),
        wp(-0.22, 0.12),
        wp(0.0, -0.74),
        5,
    );
    wings.extend_from_slice(
        &sample_cubic_3d(
            wp(0.0, -0.74),
            wp(0.22, 0.12),
            wp(0.54, 0.62),
            wp(0.92, 0.36),
            5,
        )[1..],
    );
    b.add_tube_3d(&wings, |_| 0.0040, 3, MAT_METAL_ACCENT, 0, false);
}

fn fp32_slat<F: Fn(f32, f32, f32) -> [f32; 3]>(
    fp3: &F,
    sw: f32,
    sy: f32,
    i: usize,
    steps: usize,
) -> [f32; 3] {
    fp3(-sw + (2.0 * sw * i as f32) / steps as f32, sy, 0.006)
}

fn format_mazda3_manifest(anchors: [[f32; 3]; 7]) -> String {
    let fmt3 = |v: [f32; 3]| format!("[{:.4}, {:.4}, {:.4}]", v[0], v[1], v[2]);
    format!(
        "# Shipped default Greenlight Kodo 3D vehicle pack: 2014-2018 Mazda3 BM/BN Hatchback.\n\
         # Canonical metric coordinates: +Z front, +Y up, y = 0.0 ground plane.\n\
         id = \"mazda3-bm-hatch\"\n\
         display_name = \"Mazda3 Hatchback (2014-2018)\"\n\
         scale_fit = 1.0\n\
         wheel_centers = [\n  [-0.7780, 0.3240, 1.3000],\n  [0.7780, 0.3240, 1.3000],\n  [-0.7780, 0.3240, -1.4000],\n  [0.7780, 0.3240, -1.4000]\n]\n\
         engine_bay_anchor = [0.0000, 0.9200, 1.3400]\n\
         ieloop_overlay_fit = [0.0000, 0.0000]\n\
         extract_creases = true\n\
         crease_angle_deg = 42.0\n\
         feature_line_width_m = 0.0180\n\
         \n\
         [lamp_bloom_anchors]\n\
         front_l = {}\n\
         front_r = {}\n\
         rear_l = {}\n\
         rear_r = {}\n\
         fog_l = {}\n\
         fog_r = {}\n\
         chmsl = {}\n",
        fmt3(anchors[0]),
        fmt3(anchors[1]),
        fmt3(anchors[2]),
        fmt3(anchors[3]),
        fmt3(anchors[4]),
        fmt3(anchors[5]),
        fmt3(anchors[6]),
    )
}
