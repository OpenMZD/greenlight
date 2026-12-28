// SPDX-License-Identifier: GPL-3.0-or-later
//! Kodo Obsidian atmospheric sculptural motifs on [`RibbonBatcher`]: Home 3D curved horizon,
//! ignition wake / ACC-OFF exhale spark, CarPlay carrier arcs, Settings orbital rings, and the
//! 7-strand audio-breathing woven silk wave.

use std::f32::consts::PI;

use super::{RibbonBatcher, smoothstep};

/// Style descriptor for the Home 3D curved horizon ribbon pair.
#[derive(Debug, Clone, Copy)]
pub struct HomeHorizonStyle {
    pub bg_z: f32,
    pub cobalt_tint: f32,
    pub col_a: [f32; 3],
    pub cp_wave: f32,
    pub ripple: f32,
    pub vis: f32,
    pub day_boost: f32,
}

/// Style descriptor for the 7-strand woven silk wave shared by Home Stop 1 and Audio.
#[derive(Debug, Clone, Copy)]
pub struct SilkWaveStyle {
    pub base_y: f32,
    pub focus_x: f32,
    pub amp_scale: f32,
    pub t_sec: f32,
    pub base_rgb: [f32; 3],
    pub cp_wave: f32,
    pub alpha: f32,
}

impl RibbonBatcher {
    /// Draw the signature Home 3D Curved Horizon Line + soft mist + emerald CarPlay arrival shimmer
    /// + subtle cobalt meridian tint when near Stop 2 (Offline Maps), in a single ribbon pair!
    pub fn push_home_horizon(&mut self, style: HomeHorizonStyle) {
        if style.vis <= 0.005 {
            return;
        }
        const STEPS: usize = 40;
        let curve_drop = 19.0 * (1.0 - style.bg_z * 0.45);
        let has_cp_pulse = (-0.25..=1.25).contains(&style.cp_wave);
        let cobalt = style.cobalt_tint.clamp(0.0, 1.0);

        let mut cols = [(0.0f32, 0.0f32, 0.0f32); STEPS + 1];
        for (i, slot) in cols.iter_mut().enumerate() {
            let x = 20.0 + (760.0 * i as f32) / STEPS as f32;
            let hnx = (x - 400.0) / 350.0;
            let y = 266.0 + hnx * hnx * curve_drop;
            let taper = (-hnx * hnx * 1.85).exp();
            *slot = (x, y, taper);
        }

        let base_mr = (style.col_a[0] + 0.28).min(1.0);
        let base_mg = (style.col_a[1] + 0.28).min(1.0);
        let base_mb = (style.col_a[2] + 0.28).min(1.0);
        let cob_mist_mix = cobalt * 0.42;
        let mr = base_mr + (0.42 - base_mr) * cob_mist_mix;
        let mg = base_mg + (0.70 - base_mg) * cob_mist_mix;
        let mb = base_mb + (0.98 - base_mb) * cob_mist_mix;
        let mist_gain = 0.14 * (1.0 + 0.35 * cobalt) * style.day_boost * style.vis;

        self.pts_scratch.clear();
        for &(x, y, taper) in &cols {
            self.pts_scratch
                .push((x, y, [mr, mg, mb, taper * mist_gain]));
        }
        self.extrude_scratch(19.0, 0.085, false);

        let cob_core_mix = cobalt * 0.34;
        let cr_base = 0.95 + (0.42 - 0.95) * cob_core_mix;
        let cg_base = 0.97 + (0.70 - 0.97) * cob_core_mix;
        let cb_base = 1.00 + (0.98 - 1.00) * cob_core_mix;
        let core_gain = (0.62 + 0.20 * style.ripple) * (1.0 + 0.14 * cobalt) * style.day_boost;

        self.pts_scratch.clear();
        for &(x, y, taper) in &cols {
            let cp_pulse = if has_cp_pulse {
                let d = (x / 800.0 - style.cp_wave) / 0.09;
                (-d * d).exp()
            } else {
                0.0
            };
            let mix_t = cp_pulse * 0.85;
            let r = cr_base + (0.32 - cr_base) * mix_t;
            let g = cg_base + (0.96 - cg_base) * mix_t;
            let b = cb_base + (0.62 - cb_base) * mix_t;
            let a = (taper * core_gain + cp_pulse * 0.72) * style.vis;
            self.pts_scratch.push((x, y, [r, g, b, a.min(1.0)]));
        }
        self.extrude_scratch(5.0, 0.88, false);
    }

    /// Ignition Wake / ACC-OFF Horizon Exhale pinpoint starlight spark + horizon line.
    pub fn push_wake_spark(&mut self, wake: f32, exhaling: bool) {
        let max_wake = if exhaling { 0.985 } else { 0.96 };
        if wake <= 0.005 || wake >= max_wake {
            return;
        }
        let w = wake.clamp(0.0, 1.0);
        if exhaling {
            let cy = 266.0f32;
            let wake_len = (350.0 * smoothstep(0.04, 0.76, w)).max(2.0);
            let line_fade = smoothstep(0.02, 0.22, w) * (1.0 - smoothstep(0.62, 0.88, w)) * 0.82;
            if line_fade > 0.01 && wake_len > 4.0 {
                let steps = 40usize;
                let curve_drop = 18.4 * smoothstep(0.06, 0.76, w);
                self.pts_scratch.clear();
                for i in 0..=steps {
                    let wnx = -1.6 + 3.2 * (i as f32 / steps as f32);
                    let x = 400.0 + wnx * wake_len;
                    let y = cy + wnx * wnx * curve_drop;
                    let a = (-wnx * wnx * 1.9).exp() * line_fade;
                    self.pts_scratch.push((x, y, [0.95, 0.97, 1.0, a]));
                }
                self.extrude_scratch(5.0, 1.12, false);
            }
            let ember_a = (smoothstep(0.0, 0.22, w) * smoothstep(0.84, 0.26, w)).clamp(0.0, 1.0);
            if ember_a > 0.005 {
                self.push_radial_glow(400.0, cy, 46.0, 0.12, [0.95, 0.97, 1.0, ember_a * 0.88]);
                self.push_disc(
                    400.0,
                    cy,
                    2.6 * smoothstep(0.02, 0.26, w),
                    [1.0, 1.0, 1.0, ember_a],
                );
            }
            return;
        }

        let s0 = smoothstep(0.0, 0.72, w);
        let cy = 240.0 + (266.0 - 240.0) * s0;
        let spark_a = (w * PI).sin();
        self.push_radial_glow(400.0, cy, 42.0, 0.14, [0.95, 0.97, 1.0, spark_a.min(1.0)]);

        let wake_len = (350.0 * smoothstep(0.04, 0.88, w)).max(2.0);
        let line_fade = (1.0 - smoothstep(0.65, 0.96, w)) * 0.65;
        if line_fade > 0.01 && wake_len > 4.0 {
            let steps = 40usize;
            self.pts_scratch.clear();
            for i in 0..=steps {
                let wnx = -1.6 + 3.2 * (i as f32 / steps as f32);
                let x = 400.0 + wnx * wake_len;
                let y = cy + wnx * wnx * 19.0;
                let a = (-wnx * wnx * 1.9).exp() * line_fade;
                self.pts_scratch.push((x, y, [0.95, 0.97, 1.0, a]));
            }
            self.extrude_scratch(5.0, 1.28, false);
        }
    }

    /// Stop 0: CarPlay upper wireless carrier arcs (3 continuously expanding seamless ribbons
    /// around `(400, 206)`).
    pub fn push_carplay_carrier_arcs(
        &mut self,
        col_a: [f32; 3],
        t_sec: f32,
        weight: f32,
        day_boost: f32,
    ) {
        if weight <= 0.01 {
            return;
        }
        let rgb = [
            (col_a[0] + 0.32).min(1.0),
            (col_a[1] + 0.32).min(1.0),
            (col_a[2] + 0.32).min(1.0),
        ];
        let steps = 28usize;
        for k in 0..3 {
            let p = (t_sec * 0.055 + (k as f32) / 3.0).rem_euclid(1.0);
            let base_rad = 68.0 + p * 168.0;
            let life_alpha =
                smoothstep(0.0, 0.22, p) * smoothstep(1.0, 0.38, p) * 0.18 * weight * day_boost;
            if life_alpha <= 0.002 {
                continue;
            }
            self.pts_scratch.clear();
            for i in 0..=steps {
                let u = i as f32 / steps as f32;
                let ang = -PI * 1.12 + u * (PI * 1.24);
                let wave = 4.2 * (ang * 3.0 + t_sec * 0.30 - base_rad * 0.022).sin();
                let rad = base_rad + wave;
                let sin_a = ang.sin();
                let upper_mask = smoothstep(0.18, -0.35, sin_a);
                let a = life_alpha * upper_mask;
                self.pts_scratch.push((
                    400.0 + ang.cos() * rad,
                    206.0 + sin_a * rad,
                    [rgb[0], rgb[1], rgb[2], a],
                ));
            }
            self.extrude_scratch(5.2, 0.52, false);
        }
    }

    /// Stop 2: Settings brushed-titanium dual orbital rings around `(400, 206)`.
    pub fn push_settings_orbital_rings(
        &mut self,
        col_a: [f32; 3],
        t_sec: f32,
        weight: f32,
        day_boost: f32,
    ) {
        if weight <= 0.01 {
            return;
        }
        let rgb = [
            (col_a[0] + 0.34).min(1.0),
            (col_a[1] + 0.34).min(1.0),
            (col_a[2] + 0.34).min(1.0),
        ];
        let steps = 44usize;
        for (base_r, phase_sign, speed, rate, alpha_mul) in [
            (106.0f32, 1.0f32, 0.40f32, 0.65f32, 0.14f32),
            (126.0f32, -1.0f32, 0.35f32, 0.55f32, 0.10f32),
        ] {
            self.pts_scratch.clear();
            for i in 0..steps {
                let ang = (i as f32 / steps as f32) * PI * 2.0;
                let osc = if phase_sign > 0.0 {
                    (ang * 3.0 + t_sec * speed).sin()
                } else {
                    (ang * 3.0 - t_sec * speed).cos()
                };
                let rad = base_r + 5.0 * osc;
                self.pts_scratch.push((
                    400.0 + ang.cos() * rad,
                    206.0 + ang.sin() * rad,
                    [rgb[0], rgb[1], rgb[2], alpha_mul * weight * day_boost],
                ));
            }
            self.extrude_scratch(6.5, rate, true);
        }
    }

    /// 7-Strand Audio-Breathing Woven Silk Wave (shared by Home Stop 1 & FM/USB Audio screen!).
    pub fn push_woven_silk_wave(&mut self, style: SilkWaveStyle) {
        if style.alpha <= 0.005 || style.amp_scale <= 0.005 {
            return;
        }
        const STEPS: usize = 36;
        let has_cp_pulse = (-0.25..=1.25).contains(&style.cp_wave);

        #[derive(Clone, Copy, Default)]
        struct SilkCol {
            x: f32,
            edge: f32,
            env: f32,
            macro_y: f32,
            cp_pulse: f32,
            r: f32,
            g: f32,
            b: f32,
        }
        let mut cols = [SilkCol::default(); STEPS + 1];
        for (i, slot) in cols.iter_mut().enumerate() {
            let x = 16.0 + (768.0 * i as f32) / STEPS as f32;
            let edge = smoothstep(0.0, 68.0, x) * smoothstep(800.0, 732.0, x);
            let env = 0.55 + 0.45 * (-((x - style.focus_x) / 210.0).powi(2)).exp();
            let macro_y = (x * 0.0155 - style.t_sec * 0.85).sin() * 19.0 * style.amp_scale * env
                + (x * 0.0085 + style.t_sec * 0.42).sin() * 9.0 * style.amp_scale;
            let cp_pulse = if has_cp_pulse {
                let d = (x / 800.0 - style.cp_wave) / 0.09;
                (-d * d).exp()
            } else {
                0.0
            };
            let mix_t = cp_pulse * 0.90;
            *slot = SilkCol {
                x,
                edge,
                env,
                macro_y,
                cp_pulse,
                r: style.base_rgb[0] + (0.72 - style.base_rgb[0]) * mix_t,
                g: style.base_rgb[1] + (0.95 - style.base_rgb[1]) * mix_t,
                b: style.base_rgb[2] + (0.84 - style.base_rgb[2]) * mix_t,
            };
        }

        let mist_gain = 0.14 * style.amp_scale * style.alpha;
        self.pts_scratch.clear();
        for c in &cols {
            self.pts_scratch.push((
                c.x,
                style.base_y + c.macro_y,
                [
                    style.base_rgb[0],
                    style.base_rgb[1],
                    style.base_rgb[2],
                    mist_gain * c.edge,
                ],
            ));
        }
        self.extrude_scratch(24.0, 0.065, false);

        for s in 0..7 {
            let fi = s as f32 - 3.0;
            let strand_w = 1.0 - fi.abs() * 0.17;
            let strand_gain = 0.34 * strand_w * style.alpha;
            let spread_mul = 5.2 * fi * style.amp_scale;
            let phase_off = fi * 0.14 - style.t_sec * 0.65;
            self.pts_scratch.clear();
            for c in &cols {
                let spread = (c.x * 0.0135 + phase_off).sin() * spread_mul * c.env;
                let a = (strand_gain * c.edge * (1.0 + c.cp_pulse * 0.85)).min(1.0);
                self.pts_scratch
                    .push((c.x, style.base_y + c.macro_y + spread, [c.r, c.g, c.b, a]));
            }
            self.extrude_scratch(3.1, 1.15, false);
        }
    }

    /// Evaluate the exact macro center-line Y of `push_woven_silk_wave` at `node_x` (for starlight preset nodes).
    pub fn silk_wave_y(node_x: f32, base_y: f32, focus_x: f32, amp_scale: f32, t_sec: f32) -> f32 {
        let env = 0.55 + 0.45 * (-((node_x - focus_x) / 210.0).powi(2)).exp();
        let macro_y = (node_x * 0.0155 - t_sec * 0.85).sin() * 19.0 * amp_scale * env
            + (node_x * 0.0085 + t_sec * 0.42).sin() * 9.0 * amp_scale;
        base_y + macro_y
    }
}
