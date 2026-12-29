// SPDX-License-Identifier: GPL-3.0-or-later
//! Right-handed OpenGL 3D camera, asymmetric perspective projection, conservative shape-matched
//! SSAA sub-rect bounding math, and 800x480 screen-anchor projection.

use crate::glcar::GlCarMesh;
use crate::{SCREEN_H, SCREEN_W};

/// Target vertical anchor in canonical vehicle meters (mid-flank height above ground `y = 0`).
const TARGET_Y_M: f32 = 0.62;
/// Perspective near clip plane in meters.
const NEAR_M: f32 = 0.25;
/// Perspective far clip plane in meters.
const FAR_M: f32 = 40.0;
/// Logical-pixel safety margin added around the conservative projected silhouette on all 4 sides
/// (`3-4` SSAA subpixels per side) so triangle silhouettes never clip or touch FBO rect borders.
const SSAA_RECT_PAD_PX: f32 = 2.0;
/// Conservative spatial grid divisions for precomputing tight mesh sub-AABBs (`Z x X`).
const SSAA_GRID_NZ: usize = 8;
const SSAA_GRID_NX: usize = 4;

/// Axis-aligned 3D bounding box in canonical model space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Aabb3 {
    pub(crate) min: [f32; 3],
    pub(crate) max: [f32; 3],
}

/// Integer-aligned logical `800x480` screen rect (top-left origin) mapped onto the active
/// supersampled offscreen FBO viewport `(0, 0, vp_w, vp_h)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SsaaLogicalRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) w: i32,
    pub(crate) h: i32,
}

/// Shared 3D camera transform for both GLES2 `u_mvp` and 0.0-px locked 2D HUD anchor projection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Vehicle3dCamera {
    /// Column-major 4x4 model-view-projection matrix (`proj * view * scale_fit`).
    pub mvp: [f32; 16],
    /// Camera eye position in unscaled canonical model space (matching `v_worldPos`).
    pub cam_pos: [f32; 3],
    /// Unit vector pointing from look target toward the camera eye.
    pub cam_dir: [f32; 3],
}

/// Camera pose inputs for [`build_camera_mvp`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Vehicle3dCameraParams {
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub cx: f32,
    pub cy: f32,
    pub fov_px: f32,
    pub scale_fit: f32,
}

/// Multiply two column-major 4x4 matrices (`out = a * b`).
#[inline]
pub(crate) fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for c in 0..4 {
        for r in 0..4 {
            out[c * 4 + r] = a[r] * b[c * 4]
                + a[4 + r] * b[c * 4 + 1]
                + a[8 + r] * b[c * 4 + 2]
                + a[12 + r] * b[c * 4 + 3];
        }
    }
    out
}

/// Build the exact column-major right-handed asymmetric perspective MVP matrix centering the
/// canonical vehicle target `(0, 0.62, 0)` at logical screen coordinates `(cx, cy)`.
pub(crate) fn build_camera_mvp(p: Vehicle3dCameraParams) -> Vehicle3dCamera {
    build_camera_mvp_in_rect(p, 0.0, 0.0, SCREEN_W as f32, SCREEN_H as f32)
}

/// Build an exact sub-rect MVP mapping the logical region `[rect.x..rect.x+rect.w]` x
/// `[rect.y..rect.y+rect.h]` onto NDC `[-1..1] x [-1..1]` with zero subpixel offset relative to
/// [`build_camera_mvp`].
pub(crate) fn build_camera_mvp_for_subrect(
    p: Vehicle3dCameraParams,
    rect: SsaaLogicalRect,
) -> Vehicle3dCamera {
    build_camera_mvp_in_rect(
        p,
        rect.x as f32,
        rect.y as f32,
        rect.w as f32,
        rect.h as f32,
    )
}

fn build_camera_mvp_in_rect(
    p: Vehicle3dCameraParams,
    rect_x: f32,
    rect_y: f32,
    rect_w: f32,
    rect_h: f32,
) -> Vehicle3dCamera {
    let yaw = if p.yaw.is_finite() { p.yaw } else { 0.0 };
    let pitch = if p.pitch.is_finite() {
        p.pitch.clamp(0.01, 1.54)
    } else {
        0.13
    };
    let dist = if p.dist.is_finite() {
        p.dist.clamp(2.0, 20.0)
    } else {
        6.0
    };
    let cx = if p.cx.is_finite() { p.cx } else { 400.0 };
    let cy = if p.cy.is_finite() { p.cy } else { 240.0 };
    let fov_px = if p.fov_px.is_finite() {
        p.fov_px.clamp(200.0, 1400.0)
    } else {
        620.0
    };
    let scale = if p.scale_fit.is_finite() {
        p.scale_fit.clamp(0.25, 4.0)
    } else {
        1.0
    };

    let (sp, cp) = pitch.sin_cos();
    let (sy_ang, cy_ang) = yaw.sin_cos();

    let eye = [
        dist * cp * sy_ang,
        TARGET_Y_M + dist * sp,
        dist * cp * cy_ang,
    ];
    let target = [0.0f32, TARGET_Y_M, 0.0f32];

    let mut fx = target[0] - eye[0];
    let mut fy = target[1] - eye[1];
    let mut fz = target[2] - eye[2];
    let fl = (fx * fx + fy * fy + fz * fz).sqrt().max(1e-6);
    fx /= fl;
    fy /= fl;
    fz /= fl;

    let mut rx = -fz;
    let ry = 0.0f32;
    let mut rz = fx;
    let rl = (rx * rx + rz * rz).sqrt().max(1e-6);
    rx /= rl;
    rz /= rl;

    let ux = ry * fz - rz * fy;
    let uy = rz * fx - rx * fz;
    let uz = rx * fy - ry * fx;

    let view: [f32; 16] = [
        rx,
        ux,
        -fx,
        0.0,
        ry,
        uy,
        -fy,
        0.0,
        rz,
        uz,
        -fz,
        0.0,
        -(rx * eye[0] + ry * eye[1] + rz * eye[2]),
        -(ux * eye[0] + uy * eye[1] + uz * eye[2]),
        fx * eye[0] + fy * eye[1] + fz * eye[2],
        1.0,
    ];

    let half_w = (rect_w * 0.5).max(0.5);
    let half_h = (rect_h * 0.5).max(0.5);
    let sx = fov_px / half_w;
    let sy = fov_px / half_h;
    let ox = ((cx - rect_x) - half_w) / half_w;
    let oy = (half_h - (cy - rect_y)) / half_h;
    let a = -(FAR_M + NEAR_M) / (FAR_M - NEAR_M);
    let b = -(2.0 * FAR_M * NEAR_M) / (FAR_M - NEAR_M);

    let proj: [f32; 16] = [
        sx, 0.0, 0.0, 0.0, 0.0, sy, 0.0, 0.0, -ox, -oy, a, -1.0, 0.0, 0.0, b, 0.0,
    ];

    let pv = mat4_mul(&proj, &view);
    let mvp = if (scale - 1.0).abs() <= 1e-5 {
        pv
    } else {
        let model: [f32; 16] = [
            scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        mat4_mul(&pv, &model)
    };

    let inv_scale = 1.0 / scale;
    let cam_pos = [eye[0] * inv_scale, eye[1] * inv_scale, eye[2] * inv_scale];

    let dx = eye[0];
    let dy = eye[1] - TARGET_Y_M;
    let dz = eye[2];
    let dlen = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
    let cam_dir = [dx / dlen, dy / dlen, dz / dlen];

    Vehicle3dCamera {
        mvp,
        cam_pos,
        cam_dir,
    }
}

/// Project a canonical model-space 3D point `[x, y, z]` into logical `800x480` screen pixels
/// `[sx, sy, clip_w]`, returning `None` if behind the camera or non-finite.
#[inline]
pub(crate) fn project_world_to_screen(pt: [f32; 3], mvp: &[f32; 16]) -> Option<[f32; 3]> {
    let (x, y, z) = (pt[0], pt[1], pt[2]);
    let cx = mvp[0] * x + mvp[4] * y + mvp[8] * z + mvp[12];
    let cy = mvp[1] * x + mvp[5] * y + mvp[9] * z + mvp[13];
    let cw = mvp[3] * x + mvp[7] * y + mvp[11] * z + mvp[15];
    if !cw.is_finite() || cw <= 0.001 {
        return None;
    }
    let inv_w = 1.0 / cw;
    let sx = (cx * inv_w * 0.5 + 0.5) * (SCREEN_W as f32);
    let sy = (0.5 - cy * inv_w * 0.5) * (SCREEN_H as f32);
    if !sx.is_finite() || !sy.is_finite() {
        return None;
    }
    Some([sx, sy, cw])
}

/// Precompute a compact, 100% mathematically conservative set of model-space bounding boxes for
/// `mesh`: an `8 x 4` (`Z x X`) spatial partition of static chassis vertices plus 4 exact
/// rotation-invariant wheel boxes around `header.wheel_centers` so spinning wheels at any angle
/// remain strictly enclosed.
pub(crate) fn build_conservative_mesh_aabbs(mesh: &GlCarMesh) -> Vec<Aabb3> {
    let bmin = mesh.header.bbox_min;
    let bmax = mesh.header.bbox_max;
    let span_x = (bmax[0] - bmin[0]).max(0.0);
    let span_z = (bmax[2] - bmin[2]).max(0.0);
    let mut cells: [Option<Aabb3>; SSAA_GRID_NX * SSAA_GRID_NZ] =
        [None; SSAA_GRID_NX * SSAA_GRID_NZ];
    let mut wheel_x: [Option<(f32, f32, f32)>; 4] = [None; 4];

    for v in &mesh.vertices {
        let p = v.pos;
        if (1..=4).contains(&v.wheel_id) {
            let wi = usize::from(v.wheel_id - 1);
            let wc = mesh.header.wheel_centers[wi];
            let dy = p[1] - wc[1];
            let dz = p[2] - wc[2];
            let r2 = dy * dy + dz * dz;
            wheel_x[wi] = Some(match wheel_x[wi] {
                Some((mn_x, mx_x, max_r2)) => (mn_x.min(p[0]), mx_x.max(p[0]), max_r2.max(r2)),
                None => (p[0], p[0], r2),
            });
        } else {
            let ix = grid_cell_index(p[0], bmin[0], span_x, SSAA_GRID_NX);
            let iz = grid_cell_index(p[2], bmin[2], span_z, SSAA_GRID_NZ);
            let slot = &mut cells[ix * SSAA_GRID_NZ + iz];
            *slot = Some(match *slot {
                Some(b) => Aabb3 {
                    min: [b.min[0].min(p[0]), b.min[1].min(p[1]), b.min[2].min(p[2])],
                    max: [b.max[0].max(p[0]), b.max[1].max(p[1]), b.max[2].max(p[2])],
                },
                None => Aabb3 { min: p, max: p },
            });
        }
    }

    let mut out = Vec::with_capacity(SSAA_GRID_NX * SSAA_GRID_NZ + 4);
    for cell in cells.into_iter().flatten() {
        out.push(cell);
    }
    for (wi, wheel) in wheel_x.into_iter().enumerate() {
        if let Some((mn_x, mx_x, max_r2)) = wheel {
            let wc = mesh.header.wheel_centers[wi];
            let r = max_r2.sqrt();
            out.push(Aabb3 {
                min: [mn_x, wc[1] - r, wc[2] - r],
                max: [mx_x, wc[1] + r, wc[2] + r],
            });
        }
    }
    if out.is_empty() {
        out.push(Aabb3 {
            min: bmin,
            max: bmax,
        });
    }
    out
}

#[inline]
fn grid_cell_index(val: f32, lo: f32, span: f32, bins: usize) -> usize {
    if span <= 1e-6 || bins <= 1 {
        return 0;
    }
    let u = ((val - lo) / span).clamp(0.0, 1.0);
    let idx = (u * (bins as f32)) as usize;
    idx.min(bins - 1)
}

fn align_span_within_bounds(lo: i32, hi: i32, limit: i32, align: i32) -> (i32, i32) {
    let mut a = lo;
    let mut b = hi;
    if align > 1 {
        let rem = (b - a) % align;
        if rem != 0 {
            let need = align - rem;
            let grow_hi = need.min(limit - b);
            b += grow_hi;
            let left_need = need - grow_hi;
            if left_need > 0 {
                a = (a - left_need).max(0);
            }
        }
    }
    (a, b)
}

/// Project all conservative mesh `aabbs` through the full-screen `full_mvp` and return a padded,
/// integer-aligned logical `800x480` sub-rect whose width and height are multiples of `align_step`
/// (when within screen bounds) and fit strictly within `(max_logical_w, max_logical_h)`.
///
/// Fails closed to `None` (triggering direct `target_fbo` rendering) if any bounding corner lies
/// behind the near clip plane, produces non-finite coordinates, or exceeds the maximum dimensions.
pub(crate) fn compute_ssaa_logical_rect(
    aabbs: &[Aabb3],
    full_mvp: &[f32; 16],
    align_step: i32,
    max_logical_w: i32,
    max_logical_h: i32,
) -> Option<SsaaLogicalRect> {
    if aabbs.is_empty() || max_logical_w <= 0 || max_logical_h <= 0 {
        return None;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for b in aabbs {
        for x in [b.min[0], b.max[0]] {
            for y in [b.min[1], b.max[1]] {
                for z in [b.min[2], b.max[2]] {
                    let [sx, sy, cw] = project_world_to_screen([x, y, z], full_mvp)?;
                    if !cw.is_finite() || cw <= NEAR_M {
                        return None;
                    }
                    min_x = min_x.min(sx);
                    min_y = min_y.min(sy);
                    max_x = max_x.max(sx);
                    max_y = max_y.max(sy);
                }
            }
        }
    }

    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }

    let raw_x0 = (min_x - SSAA_RECT_PAD_PX)
        .floor()
        .clamp(0.0, SCREEN_W as f32) as i32;
    let raw_y0 = (min_y - SSAA_RECT_PAD_PX)
        .floor()
        .clamp(0.0, SCREEN_H as f32) as i32;
    let raw_x1 = (max_x + SSAA_RECT_PAD_PX)
        .ceil()
        .clamp(0.0, SCREEN_W as f32) as i32;
    let raw_y1 = (max_y + SSAA_RECT_PAD_PX)
        .ceil()
        .clamp(0.0, SCREEN_H as f32) as i32;
    if raw_x1 <= raw_x0 || raw_y1 <= raw_y0 {
        return None;
    }
    let (x0, x1) = align_span_within_bounds(raw_x0, raw_x1, SCREEN_W as i32, align_step);
    let (y0, y1) = align_span_within_bounds(raw_y0, raw_y1, SCREEN_H as i32, align_step);
    let w = x1 - x0;
    let h = y1 - y0;
    if w <= 0 || h <= 0 || w > max_logical_w || h > max_logical_h {
        return None;
    }
    Some(SsaaLogicalRect { x: x0, y: y0, w, h })
}
