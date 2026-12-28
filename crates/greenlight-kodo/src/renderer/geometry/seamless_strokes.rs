// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-overlap translucent stroke primitives on [`RibbonBatcher`]: watertight outward
//! semicircular caps, outward-capped segments, closed mitered polygon outlines, per-point gradient
//! circular arcs, and capsule indicator dots.

use std::f32::consts::PI;

use super::{ArcGeom, Pt, RibbonBatcher, RibbonVertex};

impl RibbonBatcher {
    /// Seamless outward semicircular round cap at `center` facing outward along `tangent`.
    /// Uses a watertight horizontal-chord triangle strip anchored directly to the base diameter
    /// `(cx ± half_w * n)` with ZERO center hub vertex (eliminating T-junction pinholes along
    /// the join with `extrude_scratch`) and ZERO overlap onto the ribbon body so translucent
    /// strokes (0.16/0.18 groove, 0.30/0.34 muted ghost, fading waves) have clean seamless tips.
    pub(super) fn push_round_cap_outward(
        &mut self,
        center: Pt,
        tangent: Pt,
        half_w: f32,
        aa: f32,
        color: [f32; 4],
    ) {
        if half_w <= 0.1 || color[3] <= 0.002 {
            return;
        }
        let (cx, cy) = center;
        let (tx, ty) = tangent;
        let len = (tx * tx + ty * ty).sqrt().max(1e-4);
        let ux = tx / len;
        let uy = ty / len;
        let nx = -uy;
        let ny = ux;
        const CAP_RINGS: usize = 7;
        let mk = |st: f32, ct: f32| RibbonVertex {
            x: cx + (ct * ux + st * nx) * half_w,
            y: cy + (ct * uy + st * ny) * half_w,
            dx: st,
            dy: ct,
            falloff: aa,
            r: color[0],
            g: color[1],
            b: color[2],
            a: color[3],
        };
        let mut prev_l = mk(1.0, 0.0);
        let mut prev_r = mk(-1.0, 0.0);
        for k in 1..CAP_RINGS {
            let phi = (k as f32 / CAP_RINGS as f32) * (0.5 * PI);
            let (ct, st) = phi.sin_cos(); // ct: 0 -> 1 outward along u, st: 1 -> 0 along n
            let cur_l = mk(st, ct);
            let cur_r = mk(-st, ct);
            self.push_quad(prev_l, cur_l, prev_r, cur_r);
            prev_l = cur_l;
            prev_r = cur_r;
        }
        let apex = mk(0.0, 1.0);
        if self.verts.len() + 3 <= self.verts.capacity() {
            self.verts.extend_from_slice(&[prev_l, prev_r, apex]);
        }
    }

    /// Seamless AA line segment with non-overlapping outward semicircular round caps (exact
    /// Canvas 2D `lineWidth` + `lineCap = 'round'` even at low translucency).
    pub(super) fn push_segment_outward_caps(
        &mut self,
        p0: Pt,
        p1: Pt,
        width: f32,
        color: [f32; 4],
    ) {
        if color[3] <= 0.002 || width <= 0.05 {
            return;
        }
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-4 {
            return;
        }
        let aa_px = 0.75_f32;
        let half_w = (width * 0.5 + aa_px * 0.5).max(0.8);
        let aa = -(aa_px / (2.0 * half_w)).clamp(0.04, 0.28);
        self.pts_scratch.clear();
        self.pts_scratch.push((p0.0, p0.1, color));
        self.pts_scratch.push((p1.0, p1.1, color));
        self.extrude_scratch(half_w, aa, false);
        self.push_round_cap_outward(p0, (-dx, -dy), half_w, aa, color);
        self.push_round_cap_outward(p1, (dx, dy), half_w, aa, color);
    }

    /// Seamless closed mitered AA polygon outline (zero overlapping corner discs even at low alpha
    /// during Concept #7 Ignition / Eclipse Retract fades!).
    pub(super) fn push_closed_polygon_stroke(&mut self, pts: &[Pt], width: f32, color: [f32; 4]) {
        let n = pts.len();
        if n < 3 || width <= 0.05 || color[3] <= 0.002 {
            return;
        }
        let aa_px = 0.75_f32;
        let half_w = (width * 0.5 + aa_px * 0.5).max(0.8);
        let aa = -(aa_px / (2.0 * half_w)).clamp(0.04, 0.28);

        let mut prev_l = RibbonVertex::default();
        let mut prev_r = RibbonVertex::default();
        let mut first_l = RibbonVertex::default();
        let mut first_r = RibbonVertex::default();

        for i in 0..n {
            let p_prev = pts[(i + n - 1) % n];
            let p = pts[i];
            let p_next = pts[(i + 1) % n];

            let mut d0x = p.0 - p_prev.0;
            let mut d0y = p.1 - p_prev.1;
            let l0 = (d0x * d0x + d0y * d0y).sqrt().max(1e-4);
            d0x /= l0;
            d0y /= l0;

            let mut d1x = p_next.0 - p.0;
            let mut d1y = p_next.1 - p.1;
            let l1 = (d1x * d1x + d1y * d1y).sqrt().max(1e-4);
            d1x /= l1;
            d1y /= l1;

            let n0x = -d0y;
            let n0y = d0x;
            let n1x = -d1y;
            let n1y = d1x;

            let mut bx = n0x + n1x;
            let mut by = n0y + n1y;
            let bl = (bx * bx + by * by).sqrt();
            let (mx, my, scale) = if bl < 1e-3 {
                (n1x, n1y, 1.0_f32)
            } else {
                bx /= bl;
                by /= bl;
                let denom = (bx * n1x + by * n1y).max(0.45);
                (bx, by, (1.0 / denom).min(2.1))
            };
            let off = half_w * scale;

            let vl = RibbonVertex {
                x: p.0 + mx * off,
                y: p.1 + my * off,
                dx: 1.0,
                dy: 0.0,
                falloff: aa,
                r: color[0],
                g: color[1],
                b: color[2],
                a: color[3],
            };
            let vr = RibbonVertex {
                x: p.0 - mx * off,
                y: p.1 - my * off,
                dx: -1.0,
                dy: 0.0,
                falloff: aa,
                r: color[0],
                g: color[1],
                b: color[2],
                a: color[3],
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
        self.push_quad(prev_l, first_l, prev_r, first_r);
    }

    /// Circular arc stroke with per-point color callback and seamless non-overlapping outward
    /// semicircular round caps at both ends (`arc.start_ang < arc.end_ang`).
    pub(super) fn push_arc_stroke_grad<F>(
        &mut self,
        arc: ArcGeom,
        width: f32,
        steps: usize,
        mut color_fn: F,
    ) where
        F: FnMut(f32, f32, f32) -> [f32; 4],
    {
        let span = arc.end_ang - arc.start_ang;
        if span <= 0.002 || width <= 0.05 || steps < 2 {
            return;
        }
        let aa_px = 0.75_f32;
        let half_w = (width * 0.5 + aa_px * 0.5).max(0.8);
        let aa = -(aa_px / (2.0 * half_w)).clamp(0.04, 0.28);
        self.pts_scratch.clear();
        for i in 0..=steps {
            let u = i as f32 / steps as f32;
            let ang = arc.start_ang + span * u;
            let (sa, ca) = ang.sin_cos();
            let px = arc.center.0 + ca * arc.radius;
            let py = arc.center.1 + sa * arc.radius;
            let col = color_fn(ang, px, py);
            self.pts_scratch.push((px, py, col));
        }
        let start_pt = self.pts_scratch[0];
        let start_next = self.pts_scratch[1];
        let end_prev = self.pts_scratch[steps - 1];
        let end_pt = self.pts_scratch[steps];
        self.extrude_scratch(half_w, aa, false);
        // Use exact first/last segment chord tangents so cap base diameter vertices coincide
        // identically with `extrude_scratch` (zero wedge gap or T-junction pinhole!).
        self.push_round_cap_outward(
            (start_pt.0, start_pt.1),
            (start_pt.0 - start_next.0, start_pt.1 - start_next.1),
            half_w,
            aa,
            start_pt.2,
        );
        self.push_round_cap_outward(
            (end_pt.0, end_pt.1),
            (end_pt.0 - end_prev.0, end_pt.1 - end_prev.1),
            half_w,
            aa,
            end_pt.2,
        );
    }

    /// Smooth rounded capsule indicator dot centered at `(cx, cy)` (Device Horizon bottom stop dots).
    pub fn push_capsule_dot(&mut self, cx: f32, cy: f32, width: f32, height: f32, color: [f32; 4]) {
        if color[3] <= 0.004 || height <= 0.2 {
            return;
        }
        let r = height * 0.5;
        let span = (width - height).max(0.0);
        if span <= 0.3 {
            self.push_disc(cx, cy, r, color);
        } else {
            self.push_segment_outward_caps(
                (cx - span * 0.5, cy),
                (cx + span * 0.5, cy),
                height,
                color,
            );
        }
    }
}
