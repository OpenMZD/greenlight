// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared 3D vector, matrix, and Bezier spline math utilities (zero external crates).

pub const MAT4_IDENTITY: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

pub fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn scale3(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

pub fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn len3(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

pub fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    len3(sub3(b, a))
}

pub fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = len3(v);
    if l > 1e-6 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}

pub fn face_normal_or_zero(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let cr = cross3(sub3(b, a), sub3(c, a));
    let l = len3(cr);
    if l > 1e-8 {
        [cr[0] / l, cr[1] / l, cr[2] / l]
    } else {
        [0.0, 0.0, 0.0]
    }
}

pub fn tri_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    normalize3(cross3(sub3(b, a), sub3(c, a)))
}

pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn eval_cubic_2d(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], p3: [f32; 2], t: f32) -> [f32; 2] {
    let m = 1.0 - t;
    let m2 = m * m;
    let t2 = t * t;
    [
        m2 * m * p0[0] + 3.0 * m2 * t * p1[0] + 3.0 * m * t2 * p2[0] + t2 * t * p3[0],
        m2 * m * p0[1] + 3.0 * m2 * t * p1[1] + 3.0 * m * t2 * p2[1] + t2 * t * p3[1],
    ]
}

pub fn sample_cubic_3d(
    p0: [f32; 3],
    p1: [f32; 3],
    p2: [f32; 3],
    p3: [f32; 3],
    steps: usize,
) -> Vec<[f32; 3]> {
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = (i as f32) / (steps as f32);
        let m = 1.0 - t;
        let m2 = m * m;
        let t2 = t * t;
        pts.push([
            m2 * m * p0[0] + 3.0 * m2 * t * p1[0] + 3.0 * m * t2 * p2[0] + t2 * t * p3[0],
            m2 * m * p0[1] + 3.0 * m2 * t * p1[1] + 3.0 * m * t2 * p2[1] + t2 * t * p3[1],
            m2 * m * p0[2] + 3.0 * m2 * t * p1[2] + 3.0 * m * t2 * p2[2] + t2 * t * p3[2],
        ]);
    }
    pts
}

pub fn trs_to_mat4(t: [f32; 3], q_raw: [f32; 4], s: [f32; 3]) -> [f32; 16] {
    let q_len =
        (q_raw[0] * q_raw[0] + q_raw[1] * q_raw[1] + q_raw[2] * q_raw[2] + q_raw[3] * q_raw[3])
            .sqrt();
    let (x, y, z, w) = if q_len > 1e-6 {
        (
            q_raw[0] / q_len,
            q_raw[1] / q_len,
            q_raw[2] / q_len,
            q_raw[3] / q_len,
        )
    } else {
        (0.0, 0.0, 0.0, 1.0)
    };
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        (1.0 - 2.0 * (yy + zz)) * s[0],
        (2.0 * (xy + wz)) * s[0],
        (2.0 * (xz - wy)) * s[0],
        0.0,
        (2.0 * (xy - wz)) * s[1],
        (1.0 - 2.0 * (xx + zz)) * s[1],
        (2.0 * (yz + wx)) * s[1],
        0.0,
        (2.0 * (xz + wy)) * s[2],
        (2.0 * (yz - wx)) * s[2],
        (1.0 - 2.0 * (xx + yy)) * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ]
}

pub fn mat4_mul(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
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

pub fn mat4_transform_point(m: [f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

pub fn mat3_det_from_mat4(m: [f32; 16]) -> f32 {
    m[0] * (m[5] * m[10] - m[9] * m[6]) - m[4] * (m[1] * m[10] - m[9] * m[2])
        + m[8] * (m[1] * m[6] - m[5] * m[2])
}

pub fn mat3_normal_from_mat4(m: [f32; 16]) -> [f32; 9] {
    let det = mat3_det_from_mat4(m);
    if det.abs() < 1e-8 {
        return [m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]];
    }
    let inv = 1.0 / det;
    // Cofactor matrix (transpose of inverse) stored column-major.
    [
        (m[5] * m[10] - m[9] * m[6]) * inv,
        (m[8] * m[6] - m[4] * m[10]) * inv,
        (m[4] * m[9] - m[8] * m[5]) * inv,
        (m[9] * m[2] - m[1] * m[10]) * inv,
        (m[0] * m[10] - m[8] * m[2]) * inv,
        (m[8] * m[1] - m[0] * m[9]) * inv,
        (m[1] * m[6] - m[5] * m[2]) * inv,
        (m[4] * m[2] - m[0] * m[6]) * inv,
        (m[0] * m[5] - m[4] * m[1]) * inv,
    ]
}

pub fn mat3_mul_vec(m: [f32; 9], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[3] * v[1] + m[6] * v[2],
        m[1] * v[0] + m[4] * v[1] + m[7] * v[2],
        m[2] * v[0] + m[5] * v[1] + m[8] * v[2],
    ]
}
