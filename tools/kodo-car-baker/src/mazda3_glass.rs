// SPDX-License-Identifier: GPL-3.0-or-later
//! Conforming 3D greenhouse glazing (`glass`), B-pillar/diffuser `trim_dark`, chrome beltline
//! (`metal_accent`), and architectural `feature_line` character ribbons for `mazda3-bm-hatch`.

use crate::glcar_write::{MAT_FEATURE_LINE, MAT_GLASS, MAT_METAL_ACCENT, MAT_TRIM_DARK};
use crate::math::{add3, normalize3, scale3};
use crate::mesh_builder::{BodySurface, MeshBuilder};

const GLASS_OFFSET_M: f32 = 0.0028;
const TRIM_OFFSET_M: f32 = 0.0040;
const CREASE_OFFSET_M: f32 = 0.0032;

pub fn add_greenhouse_and_creases(b: &mut MeshBuilder, surf: &BodySurface) {
    add_front_windshield(b, surf);
    add_side_dlo_and_pillars(b, surf);
    add_rear_hatch_window(b, surf);
    add_rear_diffuser_panel(b, surf);
    add_hood_and_shoulder_creases(b, surf);
}

fn add_front_windshield(b: &mut MeshBuilder, surf: &BodySurface) {
    let (nx, nz) = (8usize, 6usize);
    let mut grid = Vec::with_capacity((nx + 1) * (nz + 1));
    for iz in 0..=nz {
        let vz = iz as f32 / nz as f32;
        for ix in 0..=nx {
            let ux = -1.0 + 2.0 * (ix as f32 / nx as f32);
            let px_rough = ux.abs() * 0.56;
            let z_head = 0.068 + 0.11 * px_rough * px_rough;
            let z_cowl = 0.855 - 0.14 * px_rough * px_rough;
            let pz = z_head + (z_cowl - z_head) * vz;
            let ws_w = 0.495 + (0.625 - 0.495) * ((pz - 0.06) / 0.78).clamp(0.0, 1.0);
            let x = ux * ws_w;
            let px = x.abs();
            let z_final = (0.068 + 0.11 * px * px)
                + ((0.855 - 0.14 * px * px) - (0.068 + 0.11 * px * px)) * vz;
            let (pos, nrm) = surf
                .project_down(x, z_final, GLASS_OFFSET_M)
                .unwrap_or(([x, 1.15, z_final], [0.0, 0.75, 0.66]));
            grid.push(b.push_vert(pos, nrm, MAT_GLASS, 0));
        }
    }
    push_grid_quads(b, &grid, nx, nz, true);
}

fn side_dlo_y_bounds(z: f32) -> (f32, f32) {
    let y_top = if z > -0.10 {
        let uf = ((0.71 - z) / 0.81).clamp(0.0, 1.0);
        0.955 + 0.365 * (1.0 - (1.0 - uf).powf(1.52))
    } else {
        let ur = ((-0.10 - z) / 1.24).clamp(0.0, 1.0);
        1.320 + 0.044 * (ur * 2.35).sin() - 0.168 * ur * ur
    };
    let y_main = 0.944 + ((0.71 - z) / 1.72).clamp(0.0, 1.0) * 0.092;
    let u_kink = ((-1.01 - z) / 0.33).clamp(0.0, 1.0);
    let y_bot = y_main + 0.145 * u_kink.powf(1.48);
    (y_bot, y_top)
}

fn add_side_dlo_and_pillars(b: &mut MeshBuilder, surf: &BodySurface) {
    let (nz, ny) = (12usize, 3usize);
    for side in [-1.0f32, 1.0] {
        let mut grid = Vec::with_capacity((nz + 1) * (ny + 1));
        let mut belt_pts = Vec::with_capacity(nz + 1);
        let mut belt_norms = Vec::with_capacity(nz + 1);
        for iz in 0..=nz {
            let uz = iz as f32 / nz as f32;
            let z = 0.70 - uz * (0.70 + 1.33);
            let (y_bot, y_top) = side_dlo_y_bounds(z);
            let y_top_safe = y_top.max(y_bot + 0.012);
            for iy in 0..=ny {
                let uy = iy as f32 / ny as f32;
                let y = y_bot + (y_top_safe - y_bot) * uy;
                let (pos, nrm) = surf
                    .project_side(y, z, side, GLASS_OFFSET_M)
                    .unwrap_or(([side * 0.72, y, z], [side * 0.85, 0.52, 0.0]));
                grid.push(b.push_vert(pos, nrm, MAT_GLASS, 0));
            }
            if let Some((bp, bn)) = surf.project_side(y_bot - 0.005, z, side, TRIM_OFFSET_M) {
                belt_pts.push(bp);
                belt_norms.push(bn);
            }
        }
        push_grid_quads(b, &grid, ny, nz, side > 0.0);

        // Satin-chrome lower window beltline molding sweeping smoothly up the rear Kodo kink.
        b.add_ribbon_polyline(&belt_pts, &belt_norms, 0.0065, MAT_METAL_ACCENT);

        // Angled piano-black B-pillar sash + rear quarter-glass mullion + crisp hairlines.
        add_side_pillar_bar(b, surf, side, -0.35, -0.17, 0.036, true);
        add_side_pillar_bar(b, surf, side, -1.03, 0.14, 0.011, true);
    }
}

fn add_side_pillar_bar(
    b: &mut MeshBuilder,
    surf: &BodySurface,
    side: f32,
    z_base: f32,
    slope: f32,
    half_z: f32,
    emit_hairline: bool,
) {
    let steps = 4usize;
    let mut left_col = Vec::with_capacity(steps + 1);
    let mut right_col = Vec::with_capacity(steps + 1);
    let mut center_pts = Vec::with_capacity(steps + 1);
    let mut center_norms = Vec::with_capacity(steps + 1);
    let (y_bot_mid, y_top_mid) = side_dlo_y_bounds(z_base);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        let y = y_bot_mid + (y_top_mid - y_bot_mid) * u;
        let zc = z_base + (y - 1.00) * slope;
        if let Some((pl, nl)) = surf.project_side(y, zc - half_z, side, TRIM_OFFSET_M) {
            left_col.push(b.push_vert(pl, nl, MAT_TRIM_DARK, 0));
        }
        if let Some((pr, nr)) = surf.project_side(y, zc + half_z, side, TRIM_OFFSET_M) {
            right_col.push(b.push_vert(pr, nr, MAT_TRIM_DARK, 0));
        }
        if let Some((pc, nc)) = surf.project_side(y, zc, side, TRIM_OFFSET_M + 0.0012) {
            center_pts.push(pc);
            center_norms.push(nc);
        }
    }
    let n = left_col.len().min(right_col.len());
    for i in 0..n.saturating_sub(1) {
        if side < 0.0 {
            b.mesh.indices.extend_from_slice(&[
                left_col[i],
                right_col[i],
                right_col[i + 1],
                left_col[i],
                right_col[i + 1],
                left_col[i + 1],
            ]);
        } else {
            b.mesh.indices.extend_from_slice(&[
                left_col[i],
                right_col[i + 1],
                right_col[i],
                left_col[i],
                left_col[i + 1],
                right_col[i + 1],
            ]);
        }
    }
    if emit_hairline {
        b.add_ribbon_polyline(&center_pts, &center_norms, 0.0064, MAT_FEATURE_LINE);
    }
}

fn add_rear_hatch_window(b: &mut MeshBuilder, surf: &BodySurface) {
    let (nx, nz) = (8usize, 5usize);
    let mut grid = Vec::with_capacity((nx + 1) * (nz + 1));
    for iz in 0..=nz {
        let vz = iz as f32 / nz as f32;
        for ix in 0..=nx {
            let ux = -1.0 + 2.0 * (ix as f32 / nx as f32);
            let px_rough = ux.abs() * 0.55;
            let z_top = -1.665 + 0.11 * px_rough * px_rough;
            let z_bot = -2.015 + 0.15 * px_rough * px_rough;
            let pz = z_top + (z_bot - z_top) * vz;
            let u_rg = ((-pz - 1.66) / 0.36).clamp(0.0, 1.0);
            let rg_w = 0.505 + (0.605 - 0.505) * u_rg;
            let x = ux * rg_w;
            let px = x.abs();
            let z_final = (-1.665 + 0.11 * px * px)
                + ((-2.015 + 0.15 * px * px) - (-1.665 + 0.11 * px * px)) * vz;
            let (pos, nrm) = surf
                .project_down(x, z_final, GLASS_OFFSET_M)
                .unwrap_or(([x, 1.15, z_final], [0.0, 0.60, -0.80]));
            grid.push(b.push_vert(pos, nrm, MAT_GLASS, 0));
        }
    }
    push_grid_quads(b, &grid, nx, nz, false);
}

fn add_rear_diffuser_panel(b: &mut MeshBuilder, surf: &BodySurface) {
    let nx = 10usize;
    let mut top_ids = Vec::with_capacity(nx + 1);
    let mut bot_ids = Vec::with_capacity(nx + 1);
    let mut seam_pts = Vec::with_capacity(nx + 1);
    let mut seam_norms = Vec::with_capacity(nx + 1);
    for ix in 0..=nx {
        let ux = -1.0 + 2.0 * (ix as f32 / nx as f32);
        let x = ux * 0.72;
        let px = x.abs();
        let y_top = 0.515 - 0.18 * (px / 0.76).clamp(0.0, 1.0).powf(2.2);
        let y_bot = 0.275 + 0.03 * (px / 0.76).powi(2);
        let z_top = surf.raycast_z(x, y_top, -1.0) - TRIM_OFFSET_M;
        let z_bot = surf.raycast_z(x, y_bot, -1.0) - TRIM_OFFSET_M;
        let n = normalize3([x * 0.35, -0.10, -0.94]);
        top_ids.push(b.push_vert([x, y_top, z_top], n, MAT_TRIM_DARK, 0));
        bot_ids.push(b.push_vert([x, y_bot, z_bot], n, MAT_TRIM_DARK, 0));
        seam_pts.push(add3([x, y_top, z_top], scale3(n, 0.0018)));
        seam_norms.push(n);
    }
    for i in 0..nx {
        b.mesh.indices.extend_from_slice(&[
            top_ids[i],
            bot_ids[i + 1],
            bot_ids[i],
            top_ids[i],
            top_ids[i + 1],
            bot_ids[i + 1],
        ]);
    }
    b.add_ribbon_polyline(&seam_pts, &seam_norms, 0.0072, MAT_FEATURE_LINE);
}

fn add_hood_and_shoulder_creases(b: &mut MeshBuilder, surf: &BodySurface) {
    for side in [-1.0f32, 1.0] {
        // Twin sculpted hood character lines sweeping from A-pillar toward the grille brow.
        let mut hood_pts = Vec::with_capacity(11);
        let mut hood_norms = Vec::with_capacity(11);
        for i in 0..=10 {
            let u = i as f32 / 10.0;
            let z = 0.86 + u * 1.20;
            let x = side * (0.60 + (0.44 - 0.60) * u);
            if let Some((p, n)) = surf.project_down(x, z, CREASE_OFFSET_M) {
                hood_pts.push(p);
                hood_norms.push(n);
            }
        }
        b.add_ribbon_polyline(&hood_pts, &hood_norms, 0.0072, MAT_FEATURE_LINE);

        // Sweeping Kodo shoulder waist crease from front fender arch to rear quarter haunch.
        let mut waist_pts = Vec::with_capacity(17);
        let mut waist_norms = Vec::with_capacity(17);
        for i in 0..=16 {
            let u = i as f32 / 16.0;
            let z = 1.82 - u * (1.82 + 1.94);
            let y = if z > 0.50 {
                0.91 - 0.14 * ((z - 0.50) / 1.35).clamp(0.0, 1.0)
            } else {
                0.91 + 0.10 * ((0.50 - z) / 2.40).clamp(0.0, 1.0)
            };
            if let Some((p, n)) = surf.project_side(y, z, side, CREASE_OFFSET_M) {
                waist_pts.push(p);
                waist_norms.push(n);
            }
        }
        b.add_ribbon_polyline(&waist_pts, &waist_norms, 0.0072, MAT_FEATURE_LINE);
    }
}

fn push_grid_quads(b: &mut MeshBuilder, grid: &[u32], nu: usize, nv: usize, flip: bool) {
    let stride = nu + 1;
    for iv in 0..nv {
        for iu in 0..nu {
            let a = grid[iv * stride + iu];
            let bv = grid[iv * stride + iu + 1];
            let c = grid[(iv + 1) * stride + iu + 1];
            let d = grid[(iv + 1) * stride + iu];
            if flip {
                b.mesh.indices.extend_from_slice(&[a, c, bv, a, d, c]);
            } else {
                b.mesh.indices.extend_from_slice(&[a, bv, c, a, c, d]);
            }
        }
    }
}
