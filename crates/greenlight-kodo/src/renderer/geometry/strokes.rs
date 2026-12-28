// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-allocation 2D vector path, segment, circular arc, rounded-rect, and tapered filament
//! stroke primitives on [`RibbonBatcher`].

use std::f32::consts::PI;

use super::{Pt, RibbonBatcher};

/// Circular arc geometry descriptor (`start_ang -> end_ang` in radians).
#[derive(Debug, Clone, Copy)]
pub struct ArcGeom {
    pub center: Pt,
    pub radius: f32,
    pub start_ang: f32,
    pub end_ang: f32,
}

/// Luminous tapered horizontal or vertical filament descriptor.
#[derive(Debug, Clone, Copy)]
pub struct BeamSpec {
    pub center: Pt,
    pub span_radius: f32,
    pub taper_power: f32,
    pub half_w: f32,
    pub falloff_rate: f32,
    pub color: [f32; 4],
    pub steps: usize,
}

impl RibbonBatcher {
    /// Draw a single anti-aliased line segment with optional rounded end caps.
    pub fn push_segment(&mut self, p0: Pt, p1: Pt, width: f32, color: [f32; 4], round_caps: bool) {
        if color[3] <= 0.002 {
            return;
        }
        let half_w = (width * 0.5 + 0.85).max(1.0);
        let aa = -(0.85 / half_w).clamp(0.08, 0.35);
        self.pts_scratch.clear();
        self.pts_scratch.push((p0.0, p0.1, color));
        self.pts_scratch.push((p1.0, p1.1, color));
        self.extrude_scratch(half_w, aa, false);
        if round_caps {
            let r = width * 0.5;
            self.push_disc(p0.0, p0.1, r, color);
            self.push_disc(p1.0, p1.1, r, color);
        }
    }

    /// Draw a single segment whose alpha/color linearly interpolates from `col0` to `col1`.
    pub fn push_segment_grad(
        &mut self,
        p0: Pt,
        p1: Pt,
        width: f32,
        col0: [f32; 4],
        col1: [f32; 4],
    ) {
        if col0[3] <= 0.002 && col1[3] <= 0.002 {
            return;
        }
        let half_w = (width * 0.5 + 0.85).max(1.0);
        let aa = -(0.85 / half_w).clamp(0.08, 0.35);
        self.pts_scratch.clear();
        self.pts_scratch.push((p0.0, p0.1, col0));
        self.pts_scratch.push((p1.0, p1.1, col1));
        self.extrude_scratch(half_w, aa, false);
    }

    /// Draw an anti-aliased polyline with optional closing & rounded end caps (zero alloc).
    pub fn push_polyline(
        &mut self,
        pts: &[Pt],
        width: f32,
        color: [f32; 4],
        closed: bool,
        round_caps: bool,
    ) {
        if pts.len() < 2 || color[3] <= 0.002 {
            return;
        }
        let half_w = (width * 0.5 + 0.85).max(1.0);
        let aa = -(0.85 / half_w).clamp(0.08, 0.35);
        self.pts_scratch.clear();
        let cap = self.pts_scratch.capacity();
        for &(x, y) in pts.iter().take(cap) {
            self.pts_scratch.push((x, y, color));
        }
        self.extrude_scratch(half_w, aa, closed);
        if round_caps && !closed {
            let r = width * 0.5;
            if let (Some(&(x0, y0)), Some(&(x1, y1))) = (pts.first(), pts.last()) {
                self.push_disc(x0, y0, r, color);
                self.push_disc(x1, y1, r, color);
            }
        }
    }

    /// Begin a zero-allocation vector path in `pts_scratch` (supports line, quad & cubic Bézier).
    pub fn begin_path(&mut self, x: f32, y: f32, color: [f32; 4]) {
        self.pts_scratch.clear();
        if self.pts_scratch.len() < self.pts_scratch.capacity() {
            self.pts_scratch.push((x, y, color));
        }
    }

    /// Append a straight segment to the active vector path in `pts_scratch` (zero alloc).
    pub fn path_line_to(&mut self, x: f32, y: f32, color: [f32; 4]) {
        if self.pts_scratch.len() < self.pts_scratch.capacity() {
            self.pts_scratch.push((x, y, color));
        }
    }

    /// Append a sampled quadratic Bézier curve from the last path point to `end` (zero alloc).
    pub fn path_quad_to(&mut self, ctrl: Pt, end: Pt, steps: usize, color: [f32; 4]) {
        let Some(&(x0, y0, _)) = self.pts_scratch.last() else {
            self.begin_path(end.0, end.1, color);
            return;
        };
        let steps = steps.max(1);
        for i in 1..=steps {
            if self.pts_scratch.len() >= self.pts_scratch.capacity() {
                break;
            }
            let t = i as f32 / steps as f32;
            let mt = 1.0 - t;
            let px = mt * mt * x0 + 2.0 * mt * t * ctrl.0 + t * t * end.0;
            let py = mt * mt * y0 + 2.0 * mt * t * ctrl.1 + t * t * end.1;
            self.pts_scratch.push((px, py, color));
        }
    }

    /// Append a sampled cubic Bézier curve from the last path point to `end` (zero alloc).
    pub fn path_cubic_to(&mut self, c1: Pt, c2: Pt, end: Pt, steps: usize, color: [f32; 4]) {
        let Some(&(x0, y0, _)) = self.pts_scratch.last() else {
            self.begin_path(end.0, end.1, color);
            return;
        };
        let steps = steps.max(1);
        for i in 1..=steps {
            if self.pts_scratch.len() >= self.pts_scratch.capacity() {
                break;
            }
            let t = i as f32 / steps as f32;
            let mt = 1.0 - t;
            let mt2 = mt * mt;
            let t2 = t * t;
            let px = mt2 * mt * x0 + 3.0 * mt2 * t * c1.0 + 3.0 * mt * t2 * c2.0 + t2 * t * end.0;
            let py = mt2 * mt * y0 + 3.0 * mt2 * t * c1.1 + 3.0 * mt * t2 * c2.1 + t2 * t * end.1;
            self.pts_scratch.push((px, py, color));
        }
    }

    /// Stroke the active `pts_scratch` path with anti-aliased constant width (zero alloc).
    pub fn stroke_path(&mut self, width: f32, closed: bool, round_caps: bool) {
        if self.pts_scratch.len() < 2 {
            return;
        }
        let half_w = (width * 0.5 + 0.85).max(1.0);
        let aa = -(0.85 / half_w).clamp(0.08, 0.35);
        self.extrude_scratch(half_w, aa, closed);
        if round_caps && !closed {
            let r = width * 0.5;
            if let (Some(&(x0, y0, c0)), Some(&(x1, y1, c1))) =
                (self.pts_scratch.first(), self.pts_scratch.last())
            {
                self.push_disc(x0, y0, r, c0);
                self.push_disc(x1, y1, r, c1);
            }
        }
    }

    /// Stroke the active `pts_scratch` path as an exponential-falloff luminous ribbon (zero alloc).
    pub fn stroke_path_glow(&mut self, half_w: f32, falloff_rate: f32, closed: bool) {
        if self.pts_scratch.len() < 2 {
            return;
        }
        self.extrude_scratch(half_w, falloff_rate, closed);
    }

    /// Draw an anti-aliased circular arc stroke (`start_ang -> end_ang` radians, zero alloc).
    pub fn push_arc_stroke(
        &mut self,
        arc: ArcGeom,
        width: f32,
        color: [f32; 4],
        steps: usize,
        round_caps: bool,
    ) {
        if arc.radius <= 0.5 || color[3] <= 0.002 || steps < 2 {
            return;
        }
        let closed = (arc.end_ang - arc.start_ang).abs() >= core::f32::consts::TAU - 1e-3;
        let max_steps = self.pts_scratch.capacity().saturating_sub(1);
        let n = steps.min(max_steps);
        let half_w = (width * 0.5 + 0.85).max(1.0);
        let aa = -(0.85 / half_w).clamp(0.08, 0.35);
        self.pts_scratch.clear();
        let count = if closed { n } else { n + 1 };
        for i in 0..count {
            let u = i as f32 / n as f32;
            let ang = arc.start_ang + (arc.end_ang - arc.start_ang) * u;
            let (s, c) = ang.sin_cos();
            self.pts_scratch.push((
                arc.center.0 + c * arc.radius,
                arc.center.1 + s * arc.radius,
                color,
            ));
        }
        self.extrude_scratch(half_w, aa, closed);
        if round_caps && !closed {
            let r = width * 0.5;
            let (s0, c0) = arc.start_ang.sin_cos();
            let (s1, c1) = arc.end_ang.sin_cos();
            self.push_disc(
                arc.center.0 + c0 * arc.radius,
                arc.center.1 + s0 * arc.radius,
                r,
                color,
            );
            self.push_disc(
                arc.center.0 + c1 * arc.radius,
                arc.center.1 + s1 * arc.radius,
                r,
                color,
            );
        }
    }

    /// Draw a luminous exponential-falloff circular arc glow (zero alloc).
    pub fn push_arc_glow(
        &mut self,
        arc: ArcGeom,
        half_w: f32,
        falloff_rate: f32,
        color: [f32; 4],
        steps: usize,
    ) {
        if arc.radius <= 0.5 || color[3] <= 0.002 || steps < 2 {
            return;
        }
        let closed = (arc.end_ang - arc.start_ang).abs() >= core::f32::consts::TAU - 1e-3;
        let max_steps = self.pts_scratch.capacity().saturating_sub(1);
        let n = steps.min(max_steps);
        self.pts_scratch.clear();
        let count = if closed { n } else { n + 1 };
        for i in 0..count {
            let u = i as f32 / n as f32;
            let ang = arc.start_ang + (arc.end_ang - arc.start_ang) * u;
            let (s, c) = ang.sin_cos();
            self.pts_scratch.push((
                arc.center.0 + c * arc.radius,
                arc.center.1 + s * arc.radius,
                color,
            ));
        }
        self.extrude_scratch(half_w, falloff_rate, closed);
    }

    /// Draw a flat-filled convex polygon fan (e.g. lightning bolt, simple icons; zero alloc).
    pub fn push_convex_poly(&mut self, pts: &[Pt], color: [f32; 4]) {
        if pts.len() < 3 || color[3] <= 0.002 {
            return;
        }
        let p0 = pts[0];
        for i in 1..(pts.len() - 1) {
            self.push_flat_tri(p0, pts[i], pts[i + 1], color);
        }
    }

    /// Draw a filled rounded rectangle using flat triangles + 4 corner quarter-fans (zero alloc).
    pub fn push_rounded_rect_fill(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        color: [f32; 4],
    ) {
        if x1 <= x0 || y1 <= y0 || color[3] <= 0.002 {
            return;
        }
        let r = radius.clamp(0.0, ((x1 - x0) * 0.5).min((y1 - y0) * 0.5));
        if r <= 0.5 {
            self.push_gradient_rect(x0, y0, x1, y1, color, color);
            return;
        }
        self.push_gradient_rect(x0 + r, y0, x1 - r, y1, color, color);
        self.push_gradient_rect(x0, y0 + r, x0 + r, y1 - r, color, color);
        self.push_gradient_rect(x1 - r, y0 + r, x1, y1 - r, color, color);
        let corners = [
            (x1 - r, y0 + r, -PI * 0.5, 0.0),
            (x1 - r, y1 - r, 0.0, PI * 0.5),
            (x0 + r, y1 - r, PI * 0.5, PI),
            (x0 + r, y0 + r, PI, PI * 1.5),
        ];
        const SEGS: usize = 6;
        for (ccx, ccy, a0, a1) in corners {
            let mut prev = (ccx + a0.cos() * r, ccy + a0.sin() * r);
            for s in 1..=SEGS {
                let ang = a0 + (a1 - a0) * (s as f32 / SEGS as f32);
                let cur = (ccx + ang.cos() * r, ccy + ang.sin() * r);
                self.push_flat_tri((ccx, ccy), prev, cur, color);
                prev = cur;
            }
        }
    }

    /// Draw an anti-aliased rounded rectangle outline (zero alloc).
    pub fn push_rounded_rect_stroke(
        &mut self,
        min: Pt,
        max: Pt,
        radius: f32,
        width: f32,
        color: [f32; 4],
    ) {
        let (x0, y0) = min;
        let (x1, y1) = max;
        if x1 <= x0 || y1 <= y0 || color[3] <= 0.002 {
            return;
        }
        let r = radius.clamp(0.0, ((x1 - x0) * 0.5).min((y1 - y0) * 0.5));
        let half_w = (width * 0.5 + 0.85).max(1.0);
        let aa = -(0.85 / half_w).clamp(0.08, 0.35);
        self.pts_scratch.clear();
        let corners = [
            (x1 - r, y0 + r, -PI * 0.5, 0.0),
            (x1 - r, y1 - r, 0.0, PI * 0.5),
            (x0 + r, y1 - r, PI * 0.5, PI),
            (x0 + r, y0 + r, PI, PI * 1.5),
        ];
        const SEGS: usize = 6;
        for (ccx, ccy, a0, a1) in corners {
            for s in 0..=SEGS {
                let ang = a0 + (a1 - a0) * (s as f32 / SEGS as f32);
                self.pts_scratch
                    .push((ccx + ang.cos() * r, ccy + ang.sin() * r, color));
            }
        }
        self.extrude_scratch(half_w, aa, true);
    }

    /// Draw a luminous tapered horizontal filament (Settings depth hairlines, focus beams, preset beam).
    pub fn push_tapered_h_beam(&mut self, beam: BeamSpec) {
        let steps = beam
            .steps
            .min(self.pts_scratch.capacity().saturating_sub(1));
        if beam.color[3] <= 0.002 || steps < 2 {
            return;
        }
        let (cx, y) = beam.center;
        let x0 = (cx - beam.span_radius * 1.9).max(0.0);
        let x1 = (cx + beam.span_radius * 1.9).min(800.0);
        self.pts_scratch.clear();
        for i in 0..=steps {
            let u = i as f32 / steps as f32;
            let x = x0 + (x1 - x0) * u;
            let nx = (x - cx) / beam.span_radius;
            let taper = (-nx * nx * beam.taper_power).exp();
            self.pts_scratch.push((
                x,
                y,
                [
                    beam.color[0],
                    beam.color[1],
                    beam.color[2],
                    beam.color[3] * taper,
                ],
            ));
        }
        self.extrude_scratch(beam.half_w, beam.falloff_rate, false);
    }

    /// Draw a luminous tapered vertical filament (Confirm / USB overlay spatial divider).
    pub fn push_tapered_v_beam(&mut self, beam: BeamSpec) {
        let steps = beam
            .steps
            .min(self.pts_scratch.capacity().saturating_sub(1));
        if beam.color[3] <= 0.002 || steps < 2 || beam.span_radius <= 0.5 {
            return;
        }
        let (x, cy) = beam.center;
        let y0 = (cy - beam.span_radius * 1.9).max(0.0);
        let y1 = (cy + beam.span_radius * 1.9).min(480.0);
        self.pts_scratch.clear();
        for i in 0..=steps {
            let u = i as f32 / steps as f32;
            let y = y0 + (y1 - y0) * u;
            let ny = (y - cy) / beam.span_radius;
            let taper = (-ny * ny * beam.taper_power).exp();
            self.pts_scratch.push((
                x,
                y,
                [
                    beam.color[0],
                    beam.color[1],
                    beam.color[2],
                    beam.color[3] * taper,
                ],
            ));
        }
        self.extrude_scratch(beam.half_w, beam.falloff_rate, false);
    }
}
