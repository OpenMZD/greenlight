// SPDX-License-Identifier: GPL-3.0-or-later
//! Crisp zero-allocation vector UI icons on [`RibbonBatcher`]: Wi-Fi bars, Back chevron,
//! CarPlay/BT pairing emblems, Bluetooth rune, Spatial Device Horizon phone glyph, and small
//! vertical chevrons.

use std::f32::consts::PI;

use super::{ArcGeom, Pt, RibbonBatcher, RibbonVertex, smoothstep};

/// Style descriptor shared by [`RibbonBatcher::push_pairing_emblem`] and
/// [`RibbonBatcher::push_bt_pairing_emblem`].
#[derive(Debug, Clone, Copy)]
pub struct EmblemStyle {
    pub center: Pt,
    pub scale: f32,
    pub t_sec: f32,
    pub active: bool,
    pub rgb: [f32; 3],
    pub alpha: f32,
}

/// Visual connection indicator state for [`RibbonBatcher::push_phone_glyph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneGlyphState {
    Idle,
    Connecting,
    Connected,
}

/// Style descriptor for [`RibbonBatcher::push_phone_glyph`].
#[derive(Debug, Clone, Copy)]
pub struct PhoneGlyphStyle {
    pub center: Pt,
    pub scale: f32,
    pub color: [f32; 4],
    pub state: PhoneGlyphState,
    pub t_sec: f32,
}

impl RibbonBatcher {
    /// Top-bar 3-arc Wi-Fi signal icon (`cx, cy, scale`).
    pub fn push_wifi_icon(&mut self, cx: f32, cy: f32, scale: f32, color: [f32; 4]) {
        if color[3] <= 0.005 {
            return;
        }
        let start_a = -PI * 0.76;
        let end_a = -PI * 0.24;
        let cy_arc = cy + 6.2 * scale;
        let width = 2.1 * scale;
        let half_w = (width * 0.5 + 0.75).max(1.0);
        let aa = -(0.75 / half_w).clamp(0.10, 0.35);

        for &(r, mul) in &[(12.2f32, 0.90f32), (8.0f32, 0.95f32), (4.1f32, 1.0f32)] {
            let rad = r * scale;
            let c = [color[0], color[1], color[2], color[3] * mul];
            self.pts_scratch.clear();
            let segs = 6usize;
            for i in 0..=segs {
                let ang = start_a + (end_a - start_a) * (i as f32 / segs as f32);
                self.pts_scratch
                    .push((cx + ang.cos() * rad, cy_arc + ang.sin() * rad, c));
            }
            self.extrude_scratch(half_w, aa, false);
        }
        // Bottom dot
        self.push_disc(cx, cy_arc - 0.5 * scale, 1.55 * scale, color);
    }

    /// Unified sub-screen top-left hairline Back chevron `<` at `(36, 34)` (+16% car-scale).
    pub fn push_back_chevron(&mut self, color: [f32; 4]) {
        let cx = crate::layout::BACK_CHEVRON_X;
        let cy = crate::layout::BACK_CHEVRON_Y;
        self.push_segment((cx + 6.0, cy - 11.5), (cx - 5.5, cy), 2.8, color, true);
        self.push_segment((cx - 5.5, cy), (cx + 6.0, cy + 11.5), 2.8, color, true);
    }

    /// Breathing 3-arc wireless pairing emblem centered at `style.center` for CarPlay Standby.
    pub fn push_pairing_emblem(&mut self, style: EmblemStyle) {
        if style.alpha <= 0.005 {
            return;
        }
        let (cx, cy) = style.center;
        let breath = if style.active {
            0.5 + 0.5 * (style.t_sec * 1.9).sin()
        } else {
            0.2
        };
        let cy_arc = cy + 16.0 * style.scale;

        // Soft ambient glow behind emblem
        self.push_radial_glow(
            cx,
            cy,
            46.0 * style.scale,
            0.085,
            [
                style.rgb[0],
                style.rgb[1],
                style.rgb[2],
                (0.14 + 0.12 * breath) * style.alpha,
            ],
        );

        let start_a = -PI * 0.78;
        let end_a = -PI * 0.22;
        let segs = 18usize;
        for (k, &(base_r, base_mul)) in [(14.0f32, 0.96f32), (24.0, 0.74), (34.0, 0.48)]
            .iter()
            .enumerate()
        {
            let phase = if style.active {
                0.65 + 0.35 * (style.t_sec * 2.1 - (k as f32) * 0.85).sin()
            } else {
                0.55
            };
            let rad = (base_r + if style.active { 1.4 * breath } else { 0.0 }) * style.scale;
            let c = [
                style.rgb[0],
                style.rgb[1],
                style.rgb[2],
                base_mul * phase * style.alpha,
            ];
            self.pts_scratch.clear();
            for i in 0..=segs {
                let u = i as f32 / segs as f32;
                let ang = start_a + (end_a - start_a) * u;
                let end_fade = smoothstep(0.0, 0.12, u) * smoothstep(1.0, 0.88, u);
                self.pts_scratch.push((
                    cx + ang.cos() * rad,
                    cy_arc + ang.sin() * rad,
                    [c[0], c[1], c[2], c[3] * end_fade],
                ));
            }
            self.extrude_scratch(2.2 * style.scale, -0.30, false);
        }
        // Center beacon dot
        self.push_disc(
            cx,
            cy_arc - 2.0 * style.scale,
            3.4 * style.scale,
            [
                style.rgb[0],
                style.rgb[1],
                style.rgb[2],
                (0.85 + 0.15 * breath) * style.alpha,
            ],
        );
    }

    /// Bluetooth rune + outward-breathing side radio waves centered at `style.center` for
    /// Pairing Horizon & `StandbyMode::Pairing`. Emits the animated side radio waves ONLY while
    /// `style.active` is `true`; when pairing expires, leaves the calm Bluetooth rune and soft glow.
    pub fn push_bt_pairing_emblem(&mut self, style: EmblemStyle) {
        if style.alpha <= 0.005 {
            return;
        }
        let (cx, cy) = style.center;
        let scale = style.scale;
        let breath = if style.active {
            0.5 + 0.5 * (style.t_sec * 1.9).sin()
        } else {
            0.2
        };

        // Soft ambient radial glow behind Bluetooth rune
        self.push_radial_glow(
            cx,
            cy,
            46.0 * scale,
            0.085,
            [
                style.rgb[0],
                style.rgb[1],
                style.rgb[2],
                (0.14 + 0.12 * breath) * style.alpha,
            ],
        );

        // Crisp continuous Bluetooth rune polyline with round corner joints (zero miter spikes!)
        let rune = [
            (cx - 10.0 * scale, cy + 10.0 * scale),
            (cx + 10.0 * scale, cy - 10.0 * scale),
            (cx, cy - 20.0 * scale),
            (cx, cy + 20.0 * scale),
            (cx + 10.0 * scale, cy + 10.0 * scale),
            (cx - 10.0 * scale, cy - 10.0 * scale),
        ];
        self.push_map_polyline(
            &rune,
            2.2 * scale,
            None,
            [
                style.rgb[0],
                style.rgb[1],
                style.rgb[2],
                (0.88 + 0.12 * breath) * style.alpha,
            ],
            true,
        );

        if !style.active {
            return;
        }

        // 2 outward-breathing symmetric side radio arcs (±32 deg left & right) while actively pairing
        let half_arc = 32.0f32.to_radians();
        let segs = 12usize;
        for k in 0..2 {
            let p = (style.t_sec * 0.55 + (k as f32) * 0.5).rem_euclid(1.0);
            let rad = (23.0 + p * 14.0) * scale;
            let arc_alpha =
                smoothstep(0.0, 0.24, p) * smoothstep(1.0, 0.34, p) * 0.80 * style.alpha;
            if arc_alpha <= 0.004 {
                continue;
            }
            for &center_ang in &[0.0f32, PI] {
                self.pts_scratch.clear();
                for i in 0..=segs {
                    let u = i as f32 / segs as f32;
                    let ang = center_ang - half_arc + (2.0 * half_arc) * u;
                    let end_fade = smoothstep(0.0, 0.16, u) * smoothstep(1.0, 0.84, u);
                    self.pts_scratch.push((
                        cx + ang.cos() * rad,
                        cy + ang.sin() * rad,
                        [
                            style.rgb[0],
                            style.rgb[1],
                            style.rgb[2],
                            arc_alpha * end_fade,
                        ],
                    ));
                }
                self.extrude_scratch(1.8 * scale, -0.32, false);
            }
        }
    }

    /// Pure resting Bluetooth rune (`ᛒ`) without side radio arcs for the Spatial Device Horizon's
    /// `"Pair Phone"` carousel stop.
    pub fn push_bt_rune_only(&mut self, cx: f32, cy: f32, scale: f32, rgb: [f32; 3], alpha: f32) {
        if alpha <= 0.005 || scale <= 0.05 {
            return;
        }
        let rune = [
            (cx - 8.5 * scale, cy - 10.0 * scale),
            (cx + 8.5 * scale, cy + 7.5 * scale),
            (cx, cy + 16.5 * scale),
            (cx, cy - 16.5 * scale),
            (cx + 8.5 * scale, cy - 7.5 * scale),
            (cx - 8.5 * scale, cy + 10.0 * scale),
        ];
        self.push_map_polyline(
            &rune,
            2.2 * scale,
            None,
            [rgb[0], rgb[1], rgb[2], alpha],
            true,
        );
    }

    /// Minimalist rounded phone outline glyph centered at `style.center` for the Spatial Device
    /// Horizon (zero-overlap `push_closed_polygon_stroke` body + speaker pill + home bar + emerald
    /// dot/arcs).
    pub fn push_phone_glyph(&mut self, style: PhoneGlyphStyle) {
        let alpha = style.color[3];
        if alpha <= 0.005 || style.scale <= 0.05 {
            return;
        }
        let (cx, cy) = style.center;
        let scale = style.scale;
        let color = style.color;

        if matches!(
            style.state,
            PhoneGlyphState::Connected | PhoneGlyphState::Connecting
        ) {
            let pulse = if style.state == PhoneGlyphState::Connecting {
                0.55 + 0.45 * (style.t_sec * 4.4).sin()
            } else {
                1.0
            };
            self.push_radial_glow(
                cx,
                cy,
                34.0 * scale,
                2.3 / (34.0 * scale),
                [
                    110.0 / 255.0,
                    231.0 / 255.0,
                    183.0 / 255.0,
                    0.26 * pulse * alpha,
                ],
            );
        }

        // Rounded 22x38 rectangle (r = 4.5) built as one seamless closed mitered loop (0 corner overlap!)
        let hw = 11.0 * scale;
        let hh = 19.0 * scale;
        let cr = 4.5 * scale;
        let corners: [(f32, f32, f32, f32); 4] = [
            (cx + hw - cr, cy - hh + cr, -PI * 0.5, 0.0), // top-right
            (cx + hw - cr, cy + hh - cr, 0.0, PI * 0.5),  // bottom-right
            (cx - hw + cr, cy + hh - cr, PI * 0.5, PI),   // bottom-left
            (cx - hw + cr, cy - hh + cr, PI, PI * 1.5),   // top-left
        ];
        let mut pts = [(0.0f32, 0.0f32); 20];
        let mut k = 0usize;
        for &(ox, oy, a0, a1) in &corners {
            for j in 0..=4 {
                let ang = a0 + (a1 - a0) * (j as f32 / 4.0);
                let (sa, ca) = ang.sin_cos();
                pts[k] = (ox + ca * cr, oy + sa * cr);
                k += 1;
            }
        }
        self.push_closed_polygon_stroke(&pts[..k], 1.9 * scale, color);

        // Top speaker pill (-3.5..3.5, y=-13.9) and bottom home indicator (-4.5..4.5, y=15.25)
        self.push_segment_outward_caps(
            (cx - 3.5 * scale, cy - 13.9 * scale),
            (cx + 3.5 * scale, cy - 13.9 * scale),
            1.8 * scale,
            color,
        );
        self.push_segment_outward_caps(
            (cx - 4.5 * scale, cy + 15.25 * scale),
            (cx + 4.5 * scale, cy + 15.25 * scale),
            1.5 * scale,
            [color[0], color[1], color[2], alpha * 0.65],
        );

        match style.state {
            PhoneGlyphState::Connected => {
                self.push_disc(
                    cx,
                    cy,
                    3.2 * scale,
                    [52.0 / 255.0, 211.0 / 255.0, 153.0 / 255.0, alpha],
                );
            }
            PhoneGlyphState::Connecting => {
                let p = (style.t_sec * 0.85).rem_euclid(1.0);
                let arc_a = (1.0 - p) * 0.75 * alpha;
                if arc_a > 0.005 {
                    let rad = (14.0 + p * 18.0) * scale;
                    let arc_col = [110.0 / 255.0, 231.0 / 255.0, 183.0 / 255.0, arc_a];
                    self.push_arc_stroke_grad(
                        ArcGeom {
                            center: (cx, cy),
                            radius: rad,
                            start_ang: -0.55,
                            end_ang: 0.55,
                        },
                        1.5 * scale,
                        10,
                        |_, _, _| arc_col,
                    );
                    self.push_arc_stroke_grad(
                        ArcGeom {
                            center: (cx, cy),
                            radius: rad,
                            start_ang: PI - 0.55,
                            end_ang: PI + 0.55,
                        },
                        1.5 * scale,
                        10,
                        |_, _, _| arc_col,
                    );
                }
            }
            PhoneGlyphState::Idle => {}
        }
    }

    /// Clean mitered small vertical chevron (`⌄` when `up == false`, `⌃` when `up == true`)
    /// with outward round caps and ZERO overlapping vertex disc at low alpha!
    pub fn push_small_chevron_v(
        &mut self,
        center: Pt,
        half_size: (f32, f32),
        up: bool,
        width: f32,
        color: [f32; 4],
    ) {
        if color[3] <= 0.004 || width <= 0.05 {
            return;
        }
        let (cx, cy) = center;
        let (half_w, half_h) = half_size;
        let (y_end, y_tip) = if up {
            (cy + half_h, cy - half_h)
        } else {
            (cy - half_h, cy + half_h)
        };
        let p0 = (cx - half_w, y_end);
        let p1 = (cx, y_tip);
        let p2 = (cx + half_w, y_end);

        let aa_px = 0.75_f32;
        let half_t = (width * 0.5 + aa_px * 0.5).max(0.8);
        let aa = -(aa_px / (2.0 * half_t)).clamp(0.06, 0.30);

        let dx0 = p1.0 - p0.0;
        let dy0 = p1.1 - p0.1;
        let l0 = (dx0 * dx0 + dy0 * dy0).sqrt().max(1e-4);
        let u0x = dx0 / l0;
        let u0y = dy0 / l0;
        let n0x = -u0y;
        let n0y = u0x;

        let dx1 = p2.0 - p1.0;
        let dy1 = p2.1 - p1.1;
        let l1 = (dx1 * dx1 + dy1 * dy1).sqrt().max(1e-4);
        let u1x = dx1 / l1;
        let u1y = dy1 / l1;
        let n1x = -u1y;
        let n1y = u1x;

        // Exact miter normal at the tip p1
        let mut bx = n0x + n1x;
        let mut by = n0y + n1y;
        let bl = (bx * bx + by * by).sqrt().max(1e-4);
        bx /= bl;
        by /= bl;
        let denom = (bx * n0x + by * n0y).max(0.45);
        let m_off = (half_t / denom).min(half_t * 2.0);

        let mk = |x: f32, y: f32, edge: f32| RibbonVertex {
            x,
            y,
            dx: edge,
            dy: 0.0,
            falloff: aa,
            r: color[0],
            g: color[1],
            b: color[2],
            a: color[3],
        };
        let v0l = mk(p0.0 + n0x * half_t, p0.1 + n0y * half_t, 1.0);
        let v0r = mk(p0.0 - n0x * half_t, p0.1 - n0y * half_t, -1.0);
        let v1l = mk(p1.0 + bx * m_off, p1.1 + by * m_off, 1.0);
        let v1r = mk(p1.0 - bx * m_off, p1.1 - by * m_off, -1.0);
        let v2l = mk(p2.0 + n1x * half_t, p2.1 + n1y * half_t, 1.0);
        let v2r = mk(p2.0 - n1x * half_t, p2.1 - n1y * half_t, -1.0);
        self.push_quad(v0l, v1l, v0r, v1r);
        self.push_quad(v1l, v2l, v1r, v2r);
        self.push_round_cap_outward(p0, (-u0x, -u0y), half_t, aa, color);
        self.push_round_cap_outward(p2, (u1x, u1y), half_t, aa, color);
    }
}
