// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-allocation geometry-tight ribbon, glow, vector-glyph, and stack-string builders.
//!
//! Strictly obeys Rule 06: pre-allocates its vertex buffer ONCE at init (`MAX_RIBBON_VERTS`),
//! extruding tight triangle-strip meshes right around every luminous curve (<12% screen fill)
//! instead of evaluating full-screen fragment SDF loops on the Vivante GC2000.

mod home_emblems;
mod icons;
mod kodo_motifs;
mod kodo_widgets;
mod maneuver;
mod maps;
mod seamless_strokes;
mod strokes;
mod volume;
mod volume_icon;

use core::fmt::{self, Write};
use std::f32::consts::PI;

use crate::state::{
    AudioStream, VolHudPhase, ease_in_cubic_01, ease_in_out_cubic_01, ease_out_cubic_01,
    ease_out_quart_01,
};

pub use icons::{EmblemStyle, PhoneGlyphState, PhoneGlyphStyle};
pub use kodo_motifs::{HomeHorizonStyle, SilkWaveStyle};
pub use kodo_widgets::InlineSliderStyle;
pub use strokes::{ArcGeom, BeamSpec};

/// 2D screen-space point `(x, y)` in logical `800×480` pixels.
pub type Pt = (f32, f32);

/// Choreographed Concept #7 Sculpted Right Crescent motion channels (exact 280 ms Kodo Crescent
/// Ignition & 320 ms Kodo Eclipse Retract curves).
#[derive(Debug, Clone, Copy, Default)]
pub struct Concept7Motion {
    pub veil_a: f32,
    pub veil_reach: f32,
    pub arc_a: f32,
    pub arc_unfurl: f32,
    pub arc_x: f32,
    pub orb_a: f32,
    pub orb_spark: f32,
    pub icon_a: f32,
    pub icon_x: f32,
    pub icon_scale: f32,
}

impl Concept7Motion {
    #[inline]
    pub fn any_visible(&self) -> bool {
        self.veil_a > 0.005 || self.arc_a > 0.005 || self.orb_a > 0.005 || self.icon_a > 0.005
    }

    #[inline]
    pub fn scale_alpha(mut self, mul: f32) -> Self {
        let m = mul.clamp(0.0, 1.0);
        self.veil_a *= m;
        self.arc_a *= m;
        self.orb_a *= m;
        self.icon_a *= m;
        self
    }
}

/// Evaluate exact Concept #7 choreography channels for `(phase, anim_t)`.
/// If `phase == Hidden` while `fallback_alpha > 0.015` (synthetic unit-test frames), falls back
/// gracefully to settled `Shown` scaled by `fallback_alpha`.
pub fn concept7_motion(phase: VolHudPhase, anim_t: f32, fallback_alpha: f32) -> Concept7Motion {
    let t = anim_t.clamp(0.0, 1.0);
    match phase {
        VolHudPhase::Hidden => {
            if fallback_alpha > 0.015 {
                let a = fallback_alpha.clamp(0.0, 1.0);
                Concept7Motion {
                    veil_a: a,
                    veil_reach: 1.0,
                    arc_a: a,
                    arc_unfurl: 1.0,
                    arc_x: 0.0,
                    orb_a: a,
                    orb_spark: 0.0,
                    icon_a: a,
                    icon_x: 0.0,
                    icon_scale: 1.0,
                }
            } else {
                Concept7Motion {
                    arc_x: 24.0,
                    icon_x: 16.0,
                    icon_scale: 0.90,
                    ..Concept7Motion::default()
                }
            }
        }
        VolHudPhase::Shown => Concept7Motion {
            veil_a: 1.0,
            veil_reach: 1.0,
            arc_a: 1.0,
            arc_unfurl: 1.0,
            arc_x: 0.0,
            orb_a: 1.0,
            orb_spark: 0.0,
            icon_a: 1.0,
            icon_x: 0.0,
            icon_scale: 1.0,
        },
        VolHudPhase::Entering => {
            let icon_e = ease_out_quart_01(smoothstep(0.18, 0.90, t));
            Concept7Motion {
                veil_a: ease_out_cubic_01(t / 0.70),
                veil_reach: ease_out_cubic_01(t),
                arc_a: ease_out_cubic_01(t / 0.48),
                arc_unfurl: ease_in_out_cubic_01(smoothstep(0.06, 0.92, t)),
                arc_x: (1.0 - ease_out_quart_01(t)) * 22.0,
                orb_a: ease_out_cubic_01(t / 0.24),
                orb_spark: ((t / 0.46).clamp(0.0, 1.0) * PI).sin() * 0.85,
                icon_a: ease_out_cubic_01(smoothstep(0.20, 0.84, t)),
                icon_x: (1.0 - icon_e) * 16.0,
                icon_scale: 0.90 + 0.10 * icon_e,
            }
        }
        VolHudPhase::Exiting => {
            let icon_out = ease_in_cubic_01(t / 0.48);
            Concept7Motion {
                veil_a: 1.0 - smoothstep(0.28, 1.0, t),
                veil_reach: 1.0 - ease_in_cubic_01(smoothstep(0.24, 1.0, t)),
                arc_a: 1.0 - smoothstep(0.68, 0.92, t),
                arc_unfurl: 1.0 - ease_in_out_cubic_01(smoothstep(0.10, 0.80, t)),
                arc_x: ease_in_cubic_01(smoothstep(0.20, 1.0, t)) * 24.0,
                orb_a: 1.0 - smoothstep(0.76, 1.0, t),
                orb_spark: (smoothstep(0.58, 0.94, t) * PI).sin() * 0.45,
                icon_a: 1.0 - smoothstep(0.00, 0.44, t),
                icon_x: icon_out * 14.0,
                icon_scale: 1.0 - 0.09 * icon_out,
            }
        }
    }
}

/// Night stream accent RGB for Concept #7 Volume HUD streams.
#[inline]
pub const fn concept7_night_accent(stream: AudioStream) -> [f32; 3] {
    match stream {
        AudioStream::Music => [216.0 / 255.0, 232.0 / 255.0, 250.0 / 255.0],
        AudioStream::Nav => [56.0 / 255.0, 189.0 / 255.0, 248.0 / 255.0],
        AudioStream::Phone => [52.0 / 255.0, 211.0 / 255.0, 153.0 / 255.0],
    }
}

#[inline]
const fn concept7_night_hex(stream: AudioStream) -> [f32; 3] {
    match stream {
        AudioStream::Music => [1.0, 1.0, 1.0],
        AudioStream::Nav => [125.0 / 255.0, 211.0 / 255.0, 252.0 / 255.0],
        AudioStream::Phone => [110.0 / 255.0, 231.0 / 255.0, 183.0 / 255.0],
    }
}

#[inline]
const fn concept7_pearl_hex(stream: AudioStream) -> [f32; 3] {
    match stream {
        AudioStream::Music => [15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0],
        AudioStream::Nav => [3.0 / 255.0, 105.0 / 255.0, 161.0 / 255.0],
        AudioStream::Phone => [4.0 / 255.0, 120.0 / 255.0, 87.0 / 255.0],
    }
}

#[inline]
const fn concept7_pearl_rgb(stream: AudioStream) -> [f32; 3] {
    match stream {
        AudioStream::Music => [15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0],
        AudioStream::Nav => [2.0 / 255.0, 132.0 / 255.0, 199.0 / 255.0],
        AudioStream::Phone => [5.0 / 255.0, 150.0 / 255.0, 105.0 / 255.0],
    }
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        lerp_f32(a[0], b[0], t),
        lerp_f32(a[1], b[1], t),
        lerp_f32(a[2], b[2], t),
    ]
}

#[inline]
fn lerp_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        lerp_f32(a[0], b[0], t),
        lerp_f32(a[1], b[1], t),
        lerp_f32(a[2], b[2], t),
        lerp_f32(a[3], b[3], t),
    ]
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RibbonVertex {
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
    pub falloff: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

/// Fixed-capacity stack string formatter so the 60 FPS render loop performs ZERO heap allocations.
pub struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    pub fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Default for StackStr<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let avail = N.saturating_sub(self.len);
        let take = bytes.len().min(avail);
        // Ensure we don't split a UTF-8 codepoint if truncated
        let mut valid = take;
        while valid > 0 && core::str::from_utf8(&bytes[..valid]).is_err() {
            valid -= 1;
        }
        self.buf[self.len..self.len + valid].copy_from_slice(&bytes[..valid]);
        self.len += valid;
        Ok(())
    }
}

/// Pre-allocated triangle vertex batcher for all Kodo luminous ribbons, glows, discs, icons,
/// and offline vector map cartography (zero heap allocations per frame).
pub struct RibbonBatcher {
    verts: Vec<RibbonVertex>,
    /// Reusable scratch for curve/map polylines (pre-allocated to `MAX_VERTICES_PER_FEATURE = 512`).
    pts_scratch: Vec<(f32, f32, [f32; 4])>,
    /// Reusable index ring for zero-alloc ear-clipping polygon triangulation (Water & Parks).
    poly_idx_scratch: Vec<u16>,
}

impl RibbonBatcher {
    pub fn new(max_verts: usize) -> Self {
        Self {
            verts: Vec::with_capacity(max_verts),
            pts_scratch: Vec::with_capacity(512),
            poly_idx_scratch: Vec::with_capacity(512),
        }
    }

    pub fn clear(&mut self) {
        self.verts.clear();
    }

    pub fn vertices(&self) -> &[RibbonVertex] {
        &self.verts
    }

    #[inline]
    fn push_quad(
        &mut self,
        tl: RibbonVertex,
        tr: RibbonVertex,
        bl: RibbonVertex,
        br: RibbonVertex,
    ) {
        if self.verts.len() + 6 <= self.verts.capacity() {
            self.verts.extend_from_slice(&[tl, bl, tr, tr, bl, br]);
        }
    }

    #[inline]
    fn push_flat_tri(&mut self, a: Pt, b: Pt, c: Pt, color: [f32; 4]) {
        if self.verts.len() + 3 <= self.verts.capacity() {
            let mk = |(x, y): Pt| RibbonVertex {
                x,
                y,
                dx: 0.0,
                dy: 0.0,
                falloff: 0.0,
                r: color[0],
                g: color[1],
                b: color[2],
                a: color[3],
            };
            self.verts.extend_from_slice(&[mk(a), mk(b), mk(c)]);
        }
    }

    /// Solid or vertical-gradient quad (`falloff = 0.0`).
    pub fn push_gradient_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        top_col: [f32; 4],
        bot_col: [f32; 4],
    ) {
        self.push_trapezoid_grad((x0, y0), (x1, y0), (x0, y1), (x1, y1), top_col, bot_col);
    }

    /// Solid or linearly-interpolated trapezoid quad (`falloff = 0.0`, zero heap allocations).
    pub fn push_trapezoid_grad(
        &mut self,
        tl_xy: Pt,
        tr_xy: Pt,
        bl_xy: Pt,
        br_xy: Pt,
        top_col: [f32; 4],
        bot_col: [f32; 4],
    ) {
        let mk = |(x, y): Pt, c: [f32; 4]| RibbonVertex {
            x,
            y,
            dx: 0.0,
            dy: 0.0,
            falloff: 0.0,
            r: c[0],
            g: c[1],
            b: c[2],
            a: c[3],
        };
        self.push_quad(
            mk(tl_xy, top_col),
            mk(tr_xy, top_col),
            mk(bl_xy, bot_col),
            mk(br_xy, bot_col),
        );
    }

    /// Four-corner interpolated quad (`[tl, tr, bl, br]`, `falloff = 0.0`, zero heap allocations)
    /// for 2D feathered silk washes that melt smoothly to `0.0` alpha along vertical and
    /// horizontal edges.
    pub fn push_quad_4col(&mut self, corners: [Pt; 4], colors: [[f32; 4]; 4]) {
        let mk = |(x, y): Pt, c: [f32; 4]| RibbonVertex {
            x,
            y,
            dx: 0.0,
            dy: 0.0,
            falloff: 0.0,
            r: c[0],
            g: c[1],
            b: c[2],
            a: c[3],
        };
        self.push_quad(
            mk(corners[0], colors[0]),
            mk(corners[1], colors[1]),
            mk(corners[2], colors[2]),
            mk(corners[3], colors[3]),
        );
    }

    /// Anti-aliased crisp filled circle (`z = -aa_norm`).
    pub fn push_disc(&mut self, cx: f32, cy: f32, radius: f32, color: [f32; 4]) {
        if radius <= 0.05 || color[3] <= 0.002 {
            return;
        }
        let pad = radius + 1.5;
        let inv = pad / radius;
        let aa = -(0.65 / radius).clamp(0.04, 0.24);
        let mk = |ox: f32, oy: f32| RibbonVertex {
            x: cx + ox * pad,
            y: cy + oy * pad,
            dx: ox * inv,
            dy: oy * inv,
            falloff: aa,
            r: color[0],
            g: color[1],
            b: color[2],
            a: color[3],
        };
        self.push_quad(mk(-1.0, -1.0), mk(1.0, -1.0), mk(-1.0, 1.0), mk(1.0, 1.0));
    }

    /// Radial exponential glow (`exp(-length(px) * rate)`), clamped tightly to `max_radius`.
    pub fn push_radial_glow(
        &mut self,
        cx: f32,
        cy: f32,
        max_radius: f32,
        rate: f32,
        color: [f32; 4],
    ) {
        if max_radius <= 0.5 || color[3] <= 0.002 {
            return;
        }
        let eff_falloff = (rate * max_radius).max(0.01);
        let mk = |ox: f32, oy: f32| RibbonVertex {
            x: cx + ox * max_radius,
            y: cy + oy * max_radius,
            dx: ox,
            dy: oy,
            falloff: eff_falloff,
            r: color[0],
            g: color[1],
            b: color[2],
            a: color[3],
        };
        self.push_quad(mk(-1.0, -1.0), mk(1.0, -1.0), mk(-1.0, 1.0), mk(1.0, 1.0));
    }

    /// Elliptical Gaussian aura (`exp(-((dx/rx)^2 + (dy/ry)^2))`) in a tight bounding quad.
    pub fn push_gaussian_aura(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, color: [f32; 4]) {
        if rx <= 1.0 || ry <= 1.0 || color[3] <= 0.002 {
            return;
        }
        // 2.15 sigma reaches exp(-4.62) ~= 0.0098 (< 0.5/255 for 0.17 glow auras) and feathers
        // smoothly to exact 0.0 across [1.60, 2.15] in RIBBON_FRAG (-37% GC2000 fillrate vs 2.70!).
        const SIGMA: f32 = 2.15;
        let hw = rx * SIGMA;
        let hh = ry * SIGMA;
        let mk = |ox: f32, oy: f32| RibbonVertex {
            x: cx + ox * hw,
            y: cy + oy * hh,
            dx: ox * SIGMA,
            dy: oy * SIGMA,
            falloff: -2.0, // -z - 1.0 == 1.0 => exp(-dot(xy, xy))
            r: color[0],
            g: color[1],
            b: color[2],
            a: color[3],
        };
        self.push_quad(mk(-1.0, -1.0), mk(1.0, -1.0), mk(-1.0, 1.0), mk(1.0, 1.0));
    }

    /// Extrude a tight luminous polyline ribbon from `pts_scratch` with half-width `half_w`
    /// and exponential falloff `rate` (`exp(-|perp_px| * rate)`), or AA solid stroke if `rate < 0`.
    fn extrude_scratch(&mut self, half_w: f32, falloff: f32, closed: bool) {
        let n = self.pts_scratch.len();
        if n < 2 || half_w <= 0.05 {
            return;
        }
        let seg_count = if closed { n } else { n - 1 };
        let d_edge = 1.0f32;
        let eff_falloff = if falloff > 0.0 {
            (falloff * half_w).max(0.01)
        } else {
            falloff
        };

        // Compute smooth miter/average normals at each vertex
        let mut prev_l = RibbonVertex::default();
        let mut prev_r = RibbonVertex::default();
        let mut first_l = RibbonVertex::default();
        let mut first_r = RibbonVertex::default();

        for i in 0..n {
            let (x, y, col) = self.pts_scratch[i];
            let (tx, ty) = if closed {
                let (px, py, _) = self.pts_scratch[(i + n - 1) % n];
                let (nx, ny, _) = self.pts_scratch[(i + 1) % n];
                (nx - px, ny - py)
            } else if i == 0 {
                let (nx, ny, _) = self.pts_scratch[1];
                (nx - x, ny - y)
            } else if i + 1 == n {
                let (px, py, _) = self.pts_scratch[i - 1];
                (x - px, y - py)
            } else {
                let (px, py, _) = self.pts_scratch[i - 1];
                let (nx, ny, _) = self.pts_scratch[i + 1];
                (nx - px, ny - py)
            };
            let len = (tx * tx + ty * ty).sqrt().max(1e-4);
            let nx = -ty / len;
            let ny = tx / len;

            let vl = RibbonVertex {
                x: x + nx * half_w,
                y: y + ny * half_w,
                dx: d_edge,
                dy: 0.0,
                falloff: eff_falloff,
                r: col[0],
                g: col[1],
                b: col[2],
                a: col[3],
            };
            let vr = RibbonVertex {
                x: x - nx * half_w,
                y: y - ny * half_w,
                dx: -d_edge,
                dy: 0.0,
                falloff: eff_falloff,
                r: col[0],
                g: col[1],
                b: col[2],
                a: col[3],
            };

            if i == 0 {
                first_l = vl;
                first_r = vr;
            } else {
                self.push_quad(prev_l, vl, prev_r, vr);
            }
            prev_l = vl;
            prev_r = vr;
        }
        if closed && seg_count == n {
            self.push_quad(prev_l, first_l, prev_r, first_r);
        }
    }
}

#[inline]
pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
