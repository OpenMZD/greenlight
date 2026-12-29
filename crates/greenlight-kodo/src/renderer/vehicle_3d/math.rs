// SPDX-License-Identifier: GPL-3.0-or-later
//! Right-handed OpenGL 3D camera, asymmetric perspective projection, and 800x480 screen-anchor math.

use crate::{SCREEN_H, SCREEN_W};

/// Target vertical anchor in canonical vehicle meters (mid-flank height above ground `y = 0`).
const TARGET_Y_M: f32 = 0.62;
/// Perspective near clip plane in meters.
const NEAR_M: f32 = 0.25;
/// Perspective far clip plane in meters.
const FAR_M: f32 = 40.0;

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

    let half_w = (SCREEN_W as f32) * 0.5;
    let half_h = (SCREEN_H as f32) * 0.5;
    let sx = fov_px / half_w;
    let sy = fov_px / half_h;
    let ox = (cx - half_w) / half_w;
    let oy = (half_h - cy) / half_h;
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
