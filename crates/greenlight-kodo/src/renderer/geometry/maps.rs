// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-allocation offline vector map cartography primitives on [`RibbonBatcher`]: empty-state
//! perspective road ribbons, ear-clipped polygon fills, AA/glow road polylines, vehicle chevron,
//! North compass needle, zoom strokes, scale bracket, and recenter reticle.

use std::f32::consts::PI;

use super::{Pt, RibbonBatcher, RibbonVertex, smoothstep};

impl RibbonBatcher {
    /// Weaving cobalt-silver perspective road ribbons below `y = 266` for the Offline Maps
    /// optional-SD / empty state. Zero new shaders, zero heap allocations.
    pub fn push_maps_empty_perspective_roads(&mut self, t_sec: f32, vis: f32, day_boost: f32) {
        if vis <= 0.005 {
            return;
        }
        let sway = |u: f32| -> f32 { (u * 2.6 - t_sec * 0.55).sin() * 42.0 * u * u };
        let half_w = |u: f32| -> f32 { 8.0 + 290.0 * u.powf(1.45) };
        let road_y = |u: f32| -> f32 { 266.0 + 214.0 * u.powf(1.55) };

        const STEPS: usize = 30;
        // 1. Outer road edges (±1.0) with soft cobalt glow + crisp core
        for &side in &[-1.0f32, 1.0f32] {
            self.pts_scratch.clear();
            for i in 0..=STEPS {
                let u = i as f32 / STEPS as f32;
                let x = 400.0 + sway(u) + side * half_w(u);
                let y = road_y(u);
                let fade = smoothstep(0.03, 0.26, u) * smoothstep(1.0, 0.86, u);
                let a = (0.11 * fade * vis * day_boost).min(1.0);
                self.pts_scratch.push((x, y, [0.42, 0.68, 0.98, a]));
            }
            self.extrude_scratch(11.0, 0.22, false);

            self.pts_scratch.clear();
            for i in 0..=STEPS {
                let u = i as f32 / STEPS as f32;
                let x = 400.0 + sway(u) + side * half_w(u);
                let y = road_y(u);
                let fade = smoothstep(0.03, 0.24, u) * smoothstep(1.0, 0.86, u);
                let a = (0.34 * fade * vis * day_boost).min(1.0);
                self.pts_scratch.push((x, y, [0.42, 0.68, 0.98, a]));
            }
            self.extrude_scratch(2.8, 0.82, false);
        }

        // 2. Inner perspective lane shoulders (±0.46)
        for &side in &[-0.46f32, 0.46f32] {
            self.pts_scratch.clear();
            for i in 0..=STEPS {
                let u = i as f32 / STEPS as f32;
                let x = 400.0 + sway(u) + side * half_w(u);
                let y = road_y(u);
                let fade = smoothstep(0.04, 0.28, u) * smoothstep(1.0, 0.84, u);
                let a = (0.16 * fade * vis * day_boost).min(1.0);
                self.pts_scratch.push((x, y, [0.55, 0.78, 1.0, a]));
            }
            self.extrude_scratch(1.8, 1.05, false);
        }

        // 3. 5 smoothly traveling perspective center dashes along the weaving centerline
        for k in 0..5 {
            let u_k = ((k as f32) / 5.0 + t_sec * 0.14).rem_euclid(1.0);
            let dash_half = 0.032 + 0.028 * u_k;
            let u0 = (u_k - dash_half).max(0.03);
            let u1 = (u_k + dash_half).min(0.98);
            if u1 - u0 < 0.01 {
                continue;
            }
            let base_a =
                smoothstep(0.04, 0.26, u_k) * smoothstep(1.0, 0.80, u_k) * 0.36 * vis * day_boost;
            if base_a <= 0.004 {
                continue;
            }
            const DASH_SEGS: usize = 6;
            self.pts_scratch.clear();
            for i in 0..=DASH_SEGS {
                let s = i as f32 / DASH_SEGS as f32;
                let u = u0 + (u1 - u0) * s;
                let x = 400.0 + sway(u);
                let y = 266.0 + 214.0 * u.powf(1.7);
                let end_fade = smoothstep(0.0, 0.22, s) * smoothstep(1.0, 0.78, s);
                self.pts_scratch
                    .push((x, y, [0.65, 0.86, 1.0, (base_a * end_fade).min(1.0)]));
            }
            let stroke_hw = 1.6 + 1.4 * u_k;
            self.extrude_scratch(stroke_hw, 0.85, false);
        }
    }

    /// Zero-allocation ear-clipping triangulator for arbitrary simple convex & concave map
    /// polygons (Water lakes, Parks). Uses pre-allocated `poly_idx_scratch` with flat `falloff = 0.0`
    /// triangles for maximum Vivante GC2000 throughput.
    pub fn push_filled_polygon(&mut self, pts: &[Pt], color: [f32; 4]) {
        if color[3] <= 0.002 || pts.len() < 3 {
            return;
        }
        // Build deduplicated vertex index ring in pre-allocated scratch (zero heap allocs)
        // so consecutive quantized/tile-edge duplicate vertices never stall ear-clipping.
        let cap = self.poly_idx_scratch.capacity();
        self.poly_idx_scratch.clear();
        for (i, &p) in pts.iter().take(cap).enumerate() {
            if !p.0.is_finite() || !p.1.is_finite() {
                return;
            }
            if let Some(&prev_idx) = self.poly_idx_scratch.last() {
                let prev = pts[prev_idx as usize];
                if (p.0 - prev.0).abs() < 0.05 && (p.1 - prev.1).abs() < 0.05 {
                    continue;
                }
            }
            self.poly_idx_scratch.push(i as u16);
        }
        while self.poly_idx_scratch.len() >= 3 {
            let first = pts[self.poly_idx_scratch[0] as usize];
            let last = pts[*self.poly_idx_scratch.last().unwrap() as usize];
            if (first.0 - last.0).abs() < 0.05 && (first.1 - last.1).abs() < 0.05 {
                self.poly_idx_scratch.pop();
            } else {
                break;
            }
        }
        let n = self.poly_idx_scratch.len();
        if n < 3 {
            return;
        }

        // Signed area in screen coordinates (+Y down) to determine polygon orientation
        let mut area2 = 0.0f32;
        for i in 0..n {
            let p0 = pts[self.poly_idx_scratch[i] as usize];
            let p1 = pts[self.poly_idx_scratch[(i + 1) % n] as usize];
            area2 += p0.0 * p1.1 - p1.0 * p0.1;
        }
        if !area2.is_finite() || area2.abs() < 0.25 {
            return;
        }
        let winding_sign = if area2 > 0.0 { 1.0f32 } else { -1.0f32 };

        let cross =
            |a: Pt, b: Pt, c: Pt| -> f32 { (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0) };
        let point_in_tri = |p: Pt, a: Pt, b: Pt, c: Pt| -> bool {
            let c1 = cross(a, b, p) * winding_sign;
            let c2 = cross(b, c, p) * winding_sign;
            let c3 = cross(c, a, p) * winding_sign;
            c1 >= -1e-3 && c2 >= -1e-3 && c3 >= -1e-3
        };

        let mut guard = n * 4;
        while self.poly_idx_scratch.len() > 3 && guard > 0 {
            guard -= 1;
            let m = self.poly_idx_scratch.len();
            let mut clipped = false;
            for i in 0..m {
                let ia = self.poly_idx_scratch[(i + m - 1) % m] as usize;
                let ib = self.poly_idx_scratch[i] as usize;
                let ic = self.poly_idx_scratch[(i + 1) % m] as usize;
                let (a, b, c) = (pts[ia], pts[ib], pts[ic]);
                if cross(a, b, c) * winding_sign <= 1e-4 {
                    continue;
                }
                let mut contains_other = false;
                for &raw_idx in &self.poly_idx_scratch {
                    let idx = raw_idx as usize;
                    if idx == ia || idx == ib || idx == ic {
                        continue;
                    }
                    if point_in_tri(pts[idx], a, b, c) {
                        contains_other = true;
                        break;
                    }
                }
                if !contains_other {
                    self.push_flat_tri(a, b, c, color);
                    self.poly_idx_scratch.remove(i);
                    clipped = true;
                    break;
                }
            }
            if !clipped {
                // Safe bounded fallback for degenerate/self-intersecting OSM rings
                let a = pts[self.poly_idx_scratch[0] as usize];
                for k in 1..m.saturating_sub(1) {
                    let b = pts[self.poly_idx_scratch[k] as usize];
                    let c = pts[self.poly_idx_scratch[k + 1] as usize];
                    self.push_flat_tri(a, b, c, color);
                }
                return;
            }
        }
        if self.poly_idx_scratch.len() == 3 {
            let a = pts[self.poly_idx_scratch[0] as usize];
            let b = pts[self.poly_idx_scratch[1] as usize];
            let c = pts[self.poly_idx_scratch[2] as usize];
            self.push_flat_tri(a, b, c, color);
        }
    }

    /// Zero-allocation anti-aliased vector map polyline (local road, arterial casing/core, or
    /// feathered cobalt active route ribbon). Emits independent per-segment AA quads joined by
    /// circular corner discs so 90°/180° turns have uniform stroke width with ZERO V-notches!
    pub fn push_map_polyline(
        &mut self,
        pts: &[Pt],
        width: f32,
        glow_rate: Option<f32>,
        color: [f32; 4],
        round_joints: bool,
    ) {
        if color[3] <= 0.002 || pts.len() < 2 || width <= 0.1 {
            return;
        }
        let max_n = self.pts_scratch.capacity();
        self.pts_scratch.clear();
        for &(x, y) in pts.iter().take(max_n) {
            if let Some(&(px, py, _)) = self.pts_scratch.last()
                && ((x - px) * (x - px) + (y - py) * (y - py)) < 0.35 * 0.35
            {
                continue;
            }
            self.pts_scratch.push((x, y, color));
        }
        let count = self.pts_scratch.len();
        if count < 2 {
            return;
        }
        if let Some(rate) = glow_rate {
            let half_w = (width * 0.5).max(1.0);
            let eff_falloff = (rate * half_w).max(0.01);
            for i in 0..(count - 1) {
                let (x0, y0, c0) = self.pts_scratch[i];
                let (x1, y1, c1) = self.pts_scratch[i + 1];
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = (dx * dx + dy * dy).sqrt();
                if len < 0.2 {
                    continue;
                }
                let nx = -dy / len * half_w;
                let ny = dx / len * half_w;
                let mk = |x: f32, y: f32, edge: f32, c: [f32; 4]| RibbonVertex {
                    x,
                    y,
                    dx: edge,
                    dy: 0.0,
                    falloff: eff_falloff,
                    r: c[0],
                    g: c[1],
                    b: c[2],
                    a: c[3],
                };
                self.push_quad(
                    mk(x0 + nx, y0 + ny, 1.0, c0),
                    mk(x1 + nx, y1 + ny, 1.0, c1),
                    mk(x0 - nx, y0 - ny, -1.0, c0),
                    mk(x1 - nx, y1 - ny, -1.0, c1),
                );
            }
            if round_joints {
                for i in 0..count {
                    let (x, y, c) = self.pts_scratch[i];
                    self.push_radial_glow(x, y, half_w, rate, [c[0], c[1], c[2], c[3] * 0.72]);
                }
            }
        } else {
            let half_w = (width * 0.5 + 0.75).max(0.95);
            let aa = -(0.75 / half_w).clamp(0.08, 0.38);
            for i in 0..(count - 1) {
                let (x0, y0, c0) = self.pts_scratch[i];
                let (x1, y1, c1) = self.pts_scratch[i + 1];
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = (dx * dx + dy * dy).sqrt();
                if len < 0.2 {
                    continue;
                }
                let nx = -dy / len * half_w;
                let ny = dx / len * half_w;
                let mk = |x: f32, y: f32, edge: f32, c: [f32; 4]| RibbonVertex {
                    x,
                    y,
                    dx: edge,
                    dy: 0.0,
                    falloff: aa,
                    r: c[0],
                    g: c[1],
                    b: c[2],
                    a: c[3],
                };
                self.push_quad(
                    mk(x0 + nx, y0 + ny, 1.0, c0),
                    mk(x1 + nx, y1 + ny, 1.0, c1),
                    mk(x0 - nx, y0 - ny, -1.0, c0),
                    mk(x1 - nx, y1 - ny, -1.0, c1),
                );
            }
            if round_joints {
                let r = width * 0.5;
                if r >= 0.75 {
                    for i in 0..count {
                        let (x, y, c) = self.pts_scratch[i];
                        self.push_disc(x, y, r, c);
                    }
                }
            }
        }
    }

    /// Sculpted `22x26 px` `#FFFFFF` Kodo directional vehicle chevron + subtle cobalt-cyan pulse
    /// ring (`#38BDF8@0.28`, `r = 22 px`), rotated clockwise by `heading_rad` (`0` = pointing Up).
    pub fn push_vehicle_chevron(&mut self, cx: f32, cy: f32, heading_rad: f32, alpha: f32) {
        if alpha <= 0.005 {
            return;
        }
        // Subtle cobalt-cyan halo & crisp outer ring (#38BDF8 @ 0.28, r = 22 px)
        self.push_radial_glow(cx, cy, 30.0, 0.095, [0.220, 0.741, 0.973, 0.22 * alpha]);
        let segs = 32usize;
        let ring_r = 22.0f32;
        self.pts_scratch.clear();
        for i in 0..segs {
            let a = (i as f32 / segs as f32) * PI * 2.0;
            self.pts_scratch.push((
                cx + a.cos() * ring_r,
                cy + a.sin() * ring_r,
                [0.220, 0.741, 0.973, 0.28 * alpha],
            ));
        }
        self.extrude_scratch(1.5, -0.32, true);

        let (sin_h, cos_h) = heading_rad.sin_cos();
        let xform = |lx: f32, ly: f32, ox: f32, oy: f32| -> Pt {
            (
                cx + ox + lx * cos_h - ly * sin_h,
                cy + oy + lx * sin_h + ly * cos_h,
            )
        };

        // 22x26 px sculpted chevron vertices in local coordinates (nose at -13, tail wings at +13)
        let tip = (0.0f32, -13.0f32);
        let right = (11.0f32, 13.0f32);
        let notch = (0.0f32, 6.2f32);
        let left = (-11.0f32, 13.0f32);

        // Soft dark obsidian under-shadow so white chevron pops cleanly over bright arterials/routes
        let shadow_col = [0.0, 0.0, 0.0, 0.72 * alpha];
        let s_tip = xform(tip.0 * 1.12, tip.1 * 1.12, 0.0, 1.8);
        let s_r = xform(right.0 * 1.12, right.1 * 1.12, 0.0, 1.8);
        let s_n = xform(notch.0 * 1.12, notch.1 * 1.12, 0.0, 1.8);
        let s_l = xform(left.0 * 1.12, left.1 * 1.12, 0.0, 1.8);
        self.push_flat_tri(s_tip, s_r, s_n, shadow_col);
        self.push_flat_tri(s_tip, s_n, s_l, shadow_col);

        // Two-tone sculpted white chevron (left facet pure #FFF, right facet #E2E8F0)
        let w_tip = xform(tip.0, tip.1, 0.0, 0.0);
        let w_r = xform(right.0, right.1, 0.0, 0.0);
        let w_n = xform(notch.0, notch.1, 0.0, 0.0);
        let w_l = xform(left.0, left.1, 0.0, 0.0);
        self.push_flat_tri(w_tip, w_n, w_l, [1.0, 1.0, 1.0, alpha]);
        self.push_flat_tri(w_tip, w_r, w_n, [0.886, 0.910, 0.941, alpha]);
    }

    /// Minimal `28 px` Zero-Box North compass needle at `(cx, cy)` rotated by `-heading_rad`:
    /// `#F87171` red-coral North tip + `#94A3B8` slate South tail.
    pub fn push_compass_needle(&mut self, cx: f32, cy: f32, heading_rad: f32, alpha: f32) {
        if alpha <= 0.005 {
            return;
        }
        // Subtle backing shadow disc (zero card border!)
        self.push_radial_glow(cx, cy, 24.0, 0.11, [0.0, 0.0, 0.0, 0.55 * alpha]);

        let rot = -heading_rad;
        let (sr, cr) = rot.sin_cos();
        let xform = |lx: f32, ly: f32| -> Pt { (cx + lx * cr - ly * sr, cy + lx * sr + ly * cr) };

        let n_tip = xform(0.0, -14.0);
        let s_tip = xform(0.0, 14.0);
        let left = xform(-4.2, 0.0);
        let right = xform(4.2, 0.0);

        // North half: #F87171 red-coral
        self.push_flat_tri(n_tip, right, left, [0.973, 0.443, 0.443, 0.96 * alpha]);
        // South half: #94A3B8 muted slate
        self.push_flat_tri(s_tip, left, right, [0.580, 0.639, 0.722, 0.80 * alpha]);
        // Center pivot jewel
        self.push_disc(cx, cy, 2.0, [0.05, 0.07, 0.10, alpha]);
    }

    /// Quiet right-margin single-finger touch zoom strokes (`+` at `(x, y_plus)`, `-` at `(x, y_minus)`).
    /// Whisper-clean hairline `20 px`, `#CBD5E1 @ 0.72` with subtle dark under-shadow — ZERO boxes!
    pub fn push_map_zoom_controls(&mut self, x: f32, y_plus: f32, y_minus: f32, alpha: f32) {
        if alpha <= 0.005 {
            return;
        }
        let half = 10.0f32;
        let shadow = [0.0, 0.0, 0.0, 0.75 * alpha];
        let fg = [0.796, 0.835, 0.882, 0.72 * alpha];

        // Subtle soft dark backing glows so strokes stay legible over bright Day arterials
        self.push_radial_glow(x, y_plus, 20.0, 0.12, [0.0, 0.0, 0.0, 0.42 * alpha]);
        self.push_radial_glow(x, y_minus, 20.0, 0.12, [0.0, 0.0, 0.0, 0.42 * alpha]);

        // "+"
        self.push_segment(
            (x - half, y_plus + 1.0),
            (x + half, y_plus + 1.0),
            3.2,
            shadow,
            true,
        );
        self.push_segment(
            (x, y_plus - half + 1.0),
            (x, y_plus + half + 1.0),
            3.2,
            shadow,
            true,
        );
        self.push_segment((x - half, y_plus), (x + half, y_plus), 2.0, fg, true);
        self.push_segment((x, y_plus - half), (x, y_plus + half), 2.0, fg, true);

        // "-"
        self.push_segment(
            (x - half, y_minus + 1.0),
            (x + half, y_minus + 1.0),
            3.2,
            shadow,
            true,
        );
        self.push_segment((x - half, y_minus), (x + half, y_minus), 2.0, fg, true);
    }

    /// Minimal `2 px` hairline L-bracket ground scale bar at `(x, y)`.
    pub fn push_map_scale_bracket(&mut self, x: f32, y: f32, width_px: f32, alpha: f32) {
        if alpha <= 0.005 || width_px < 12.0 {
            return;
        }
        let tick_h = 6.0f32;
        let shadow = [0.0, 0.0, 0.0, 0.80 * alpha];
        let fg = [0.796, 0.835, 0.882, 0.88 * alpha];
        // Under-shadow
        self.push_segment((x, y + 1.0), (x + width_px, y + 1.0), 3.4, shadow, false);
        self.push_segment((x, y - tick_h), (x, y + 1.0), 3.4, shadow, false);
        self.push_segment(
            (x + width_px, y - tick_h),
            (x + width_px, y + 1.0),
            3.4,
            shadow,
            false,
        );
        // Foreground 2 px hairline bracket
        self.push_segment((x, y), (x + width_px, y), 2.0, fg, false);
        self.push_segment((x, y - tick_h), (x, y), 2.0, fg, false);
        self.push_segment(
            (x + width_px, y - tick_h),
            (x + width_px, y),
            2.0,
            fg,
            false,
        );
    }

    /// Subtle `18 px` center crosshair reticle shown ONLY when panned off vehicle (`#94A3B8 @ 0.55`).
    pub fn push_recenter_reticle(&mut self, cx: f32, cy: f32, alpha: f32) {
        if alpha <= 0.005 {
            return;
        }
        let inner = 3.5f32;
        let outer = 9.0f32;
        let fg = [0.580, 0.639, 0.722, 0.55 * alpha];
        self.push_segment((cx - outer, cy), (cx - inner, cy), 1.5, fg, true);
        self.push_segment((cx + inner, cy), (cx + outer, cy), 1.5, fg, true);
        self.push_segment((cx, cy - outer), (cx, cy - inner), 1.5, fg, true);
        self.push_segment((cx, cy + inner), (cx, cy + outer), 1.5, fg, true);
    }
}
