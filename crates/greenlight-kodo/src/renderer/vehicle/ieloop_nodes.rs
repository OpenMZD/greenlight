//! Vehicle Tab 1 interior 3-node power topology (`ALT`, 6-segment `EDLC Cap`, `Cabin`).

use core::fmt::Write;
use std::f32::consts::{PI, TAU};

use super::ieloop::IeloopVisual;
use super::ieloop_streams::{
    BypassArcSpec, EnergyStreamSpec, push_bypass_arc_stream, push_energy_stream,
    push_kodo_snowflake,
};
use super::{
    RGB_AMBER_WARM, RGB_EMERALD, RGB_EMERALD_BRIGHT, RGB_ICE_FROST, RGB_ICE_LIGHT, RGB_MINT_SOFT,
    RGB_SILVER_BRIGHT, RGB_SKY_BRIGHT, RGB_SKY_CYAN, RGB_SLATE_TEXT, VehicleStyle,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::ArcGeom;
use crate::state::KodoFrameState;
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

impl KodoRenderer {
    pub(super) fn draw_ieloop_power_topology(
        &mut self,
        f: &KodoFrameState,
        v: &IeloopVisual,
        front_x: f32,
        wheel_y_front: f32,
        style: VehicleStyle,
    ) {
        let tel = &f.vehicle.tel;
        let vis = style.vis;
        let day_boost = style.day_boost;
        let (alt_x, alt_y, alt_r) = (278.0f32, 236.0f32, 28.0f32);
        let (cap_x, cap_y, cap_r, ring_thick) = (418.0f32, 234.0f32, 66.0f32, 7.0f32);
        let (cab_x, cab_y, cab_r) = (568.0f32, 228.0f32, 26.0f32);

        let rest_a = if v.is_direct() {
            0.13
        } else if v.is_engine_off() {
            0.16
        } else {
            0.24
        };
        let wa_dx = alt_x - front_x;
        let wa_dy = alt_y - wheel_y_front;
        let wa_len = (wa_dx * wa_dx + wa_dy * wa_dy).sqrt().max(1.0);
        let wa_x0 = front_x + (wa_dx / wa_len) * 10.0;
        let wa_y0 = wheel_y_front + (wa_dy / wa_len) * 10.0;
        let wa_x1 = alt_x - (wa_dx / wa_len) * (alt_r - 1.0);
        let wa_y1 = alt_y - (wa_dy / wa_len) * (alt_r - 1.0);
        push_energy_stream(
            &mut self.ribbons,
            &EnergyStreamSpec {
                start: (wa_x0, wa_y0),
                end: (wa_x1, wa_y1),
                rgb: RGB_SKY_CYAN,
                intensity: v.regen_i,
                flow_px: tel.regen_flow_px,
                rest_alpha: rest_a,
            },
            vis,
            day_boost,
        );
        push_energy_stream(
            &mut self.ribbons,
            &EnergyStreamSpec {
                start: (alt_x + alt_r, alt_y),
                end: (cap_x - cap_r - 1.0, cap_y + 2.0),
                rgb: RGB_SKY_CYAN,
                intensity: v.regen_i,
                flow_px: tel.regen_flow_px,
                rest_alpha: rest_a,
            },
            vis,
            day_boost,
        );
        push_energy_stream(
            &mut self.ribbons,
            &EnergyStreamSpec {
                start: (cap_x + cap_r + 1.0, cap_y),
                end: (cab_x - cab_r, cab_y + 2.0),
                rgb: RGB_EMERALD,
                intensity: v.supply_i,
                flow_px: tel.supply_flow_px,
                rest_alpha: rest_a,
            },
            vis,
            day_boost,
        );
        push_bypass_arc_stream(
            &mut self.ribbons,
            &BypassArcSpec {
                start: (alt_x + alt_r * 0.65, alt_y - alt_r * 0.76),
                ctrl: (422.0, 100.0),
                end: (cab_x - cab_r * 0.65, cab_y - cab_r * 0.76),
                rgb: v.bypass_rgb,
                intensity: v.bypass_i,
                flow_px: tel.supply_flow_px,
            },
            vis,
            day_boost,
        );

        self.draw_ieloop_alt_node((alt_x, alt_y), alt_r, v, style);
        self.draw_ieloop_cap_node(f, (cap_x, cap_y), cap_r, ring_thick, v, style);
        self.draw_ieloop_cabin_node((cab_x, cab_y), cab_r, v, style);
    }

    fn draw_ieloop_alt_node(
        &mut self,
        center: (f32, f32),
        alt_r: f32,
        v: &IeloopVisual,
        style: VehicleStyle,
    ) {
        let (alt_x, alt_y) = center;
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let is_regen = v.is_regen();
        let is_direct = v.is_direct();
        let is_chg12v = v.is_chg12v();

        let alt_fill = if is_regen {
            [14.0 / 255.0, 42.0 / 255.0, 68.0 / 255.0, 0.96 * vis]
        } else if is_direct {
            if is_chg12v {
                [46.0 / 255.0, 34.0 / 255.0, 14.0 / 255.0, 0.96 * vis]
            } else {
                [30.0 / 255.0, 41.0 / 255.0, 59.0 / 255.0, 0.96 * vis]
            }
        } else {
            [10.0 / 255.0, 15.0 / 255.0, 24.0 / 255.0, 0.92 * vis]
        };
        let alt_stroke = if is_regen {
            rgba(RGB_SKY_BRIGHT, vis)
        } else if is_direct {
            rgba(
                if is_chg12v {
                    RGB_AMBER_WARM
                } else {
                    RGB_SILVER_BRIGHT
                },
                vis,
            )
        } else {
            [186.0 / 255.0, 206.0 / 255.0, 230.0 / 255.0, 0.44 * vis]
        };
        if is_regen || is_direct {
            let glow_rgb = if is_regen { RGB_SKY_CYAN } else { v.bypass_rgb };
            let glow_a = if is_regen { 0.34 } else { 0.26 };
            self.ribbons.push_radial_glow(
                alt_x,
                alt_y,
                alt_r + 18.0,
                0.055,
                rgba(glow_rgb, (glow_a * vis * day_boost).min(1.0)),
            );
        }
        self.ribbons.push_disc(alt_x, alt_y, alt_r, alt_fill);
        self.ribbons.push_arc_stroke(
            ArcGeom {
                center: (alt_x, alt_y),
                radius: alt_r,
                start_ang: 0.0,
                end_ang: TAU,
            },
            if is_regen || is_direct { 2.6 } else { 1.6 },
            alt_stroke,
            20,
            false,
        );
        self.text.push_text(
            "ALT",
            alt_x,
            alt_y + 1.0,
            FontWeight::Semibold,
            23.0,
            TextAlign::Center,
            if is_regen {
                [224.0 / 255.0, 242.0 / 255.0, 254.0 / 255.0, text_a]
            } else if is_direct {
                rgba(RGB_WHITE, text_a)
            } else {
                rgba(RGB_SLATE_TEXT, 0.66 * text_a)
            },
        );
    }

    fn draw_ieloop_cap_node(
        &mut self,
        f: &KodoFrameState,
        center: (f32, f32),
        cap_r: f32,
        ring_thick: f32,
        v: &IeloopVisual,
        style: VehicleStyle,
    ) {
        let (cap_x, cap_y) = center;
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let is_regen = v.is_regen();
        let is_supply = v.is_supply();
        let is_direct = v.is_direct();
        let is_engine_off = v.is_engine_off();
        let is_cold = v.is_cold;
        let cap_frac = v.cap_frac;
        let cap_pct_opt = f
            .vehicle
            .tel
            .stability
            .display_cap_pct()
            .or_else(|| f.vehicle.tel.cap_soc_pct());

        let cap_rgb = if is_regen {
            RGB_SKY_CYAN
        } else if is_supply {
            RGB_EMERALD
        } else if is_cold {
            RGB_ICE_FROST
        } else {
            RGB_SLATE_LIGHT
        };
        let cap_bright = if is_supply {
            RGB_MINT_SOFT
        } else {
            RGB_ICE_LIGHT
        };
        self.ribbons.push_disc(
            cap_x,
            cap_y,
            cap_r,
            [4.0 / 255.0, 7.0 / 255.0, 12.0 / 255.0, 0.96 * vis],
        );
        if is_cold {
            self.ribbons.push_radial_glow(
                cap_x,
                cap_y,
                cap_r,
                0.032,
                rgba(RGB_ICE_FROST, (0.16 * vis * day_boost).min(1.0)),
            );
        } else if cap_frac > 0.02 && !is_direct && !is_engine_off {
            self.ribbons.push_radial_glow(
                cap_x,
                cap_y,
                cap_r,
                0.030,
                rgba(
                    cap_rgb,
                    ((0.10 + 0.16 * cap_frac) * vis * day_boost).min(1.0),
                ),
            );
        }

        let ring_r = cap_r - (ring_thick + 0.5);
        self.draw_ieloop_cap_ring_segments(
            (cap_x, cap_y),
            (ring_r, ring_thick),
            (cap_rgb, cap_bright),
            v,
            style,
        );

        if is_cold {
            push_kodo_snowflake(&mut self.ribbons, (cap_x, cap_y), 27.0, vis, day_boost);
        } else {
            self.str_buf.clear();
            if let Some(pct) = cap_pct_opt {
                let _ = write!(self.str_buf, "{pct}%");
            } else {
                let _ = write!(self.str_buf, "--%");
            }
            let pct_col = if is_direct || is_engine_off {
                rgba(RGB_SLATE_TEXT, 0.70 * text_a)
            } else {
                rgba(RGB_WHITE, text_a)
            };
            self.text.push_text(
                self.str_buf.as_str(),
                cap_x,
                cap_y + 1.0,
                FontWeight::Semibold,
                35.0,
                TextAlign::Center,
                pct_col,
            );
        }
    }

    fn draw_ieloop_cap_ring_segments(
        &mut self,
        center: (f32, f32),
        ring: (f32, f32),
        palette: ([f32; 3], [f32; 3]),
        v: &IeloopVisual,
        style: VehicleStyle,
    ) {
        let (cap_x, cap_y) = center;
        let (ring_r, ring_thick) = ring;
        let (cap_rgb, cap_bright) = palette;
        let vis = style.vis;
        let day_boost = style.day_boost;
        let is_regen = v.is_regen();
        let is_supply = v.is_supply();
        let is_direct = v.is_direct();
        let is_engine_off = v.is_engine_off();
        let is_cold = v.is_cold;
        let cap_frac = v.cap_frac;
        let seg_count = 6usize;
        let seg_total = TAU / (seg_count as f32);
        let gap_rad = 0.16f32;
        let seg_arc = seg_total - gap_rad;
        let start_base = -PI * 0.5 + gap_rad * 0.5;
        let mut tip_end_angle: Option<f32> = None;

        let track_col = if is_cold {
            rgba(RGB_ICE_FROST, 0.22 * vis)
        } else if is_direct {
            rgba(RGB_SLATE_LIGHT, 0.16 * vis)
        } else {
            [1.0, 1.0, 1.0, 0.13 * vis]
        };
        for seg in 0..seg_count {
            let a0 = start_base + (seg as f32) * seg_total;
            let a1 = a0 + seg_arc;
            self.ribbons.push_arc_stroke(
                ArcGeom {
                    center: (cap_x, cap_y),
                    radius: ring_r,
                    start_ang: a0,
                    end_ang: a1,
                },
                ring_thick,
                track_col,
                10,
                true,
            );
            if !is_cold && !is_engine_off {
                let seg_fill = (cap_frac * (seg_count as f32) - (seg as f32)).clamp(0.0, 1.0);
                if seg_fill > 0.015 {
                    let a_fill = a0 + seg_arc * seg_fill;
                    tip_end_angle = Some(a_fill);
                    let fill_arc = ArcGeom {
                        center: (cap_x, cap_y),
                        radius: ring_r,
                        start_ang: a0,
                        end_ang: a_fill,
                    };
                    self.ribbons.push_arc_glow(
                        fill_arc,
                        ring_thick * 1.1,
                        0.26,
                        rgba(cap_rgb, (0.32 * vis * day_boost).min(1.0)),
                        10,
                    );
                    self.ribbons.push_arc_stroke(
                        fill_arc,
                        ring_thick,
                        rgba(cap_rgb, (0.90 * vis).min(1.0)),
                        10,
                        true,
                    );
                    self.ribbons.push_arc_stroke(
                        fill_arc,
                        ring_thick * 0.38,
                        rgba(cap_bright, (0.95 * vis).min(1.0)),
                        10,
                        true,
                    );
                }
            }
        }
        if let Some(tip_ang) = tip_end_angle
            && cap_frac > 0.02
            && cap_frac < 0.995
            && (is_regen || is_supply)
        {
            let (ts, tc) = tip_ang.sin_cos();
            let tx = cap_x + tc * ring_r;
            let ty = cap_y + ts * ring_r;
            self.ribbons.push_radial_glow(
                tx,
                ty,
                10.5,
                0.24,
                rgba(cap_rgb, (0.55 * vis * day_boost).min(1.0)),
            );
            self.ribbons
                .push_disc(tx, ty, 2.8, rgba(RGB_WHITE, 0.88 * vis));
        }
    }

    fn draw_ieloop_cabin_node(
        &mut self,
        center: (f32, f32),
        cab_r: f32,
        v: &IeloopVisual,
        style: VehicleStyle,
    ) {
        let (cab_x, cab_y) = center;
        let vis = style.vis;
        let day_boost = style.day_boost;
        let is_chg12v = v.is_chg12v();
        let cab_active = v.supply_i > 0.15 || v.bypass_i > 0.15;
        let cab_fill = if v.supply_i > 0.15 {
            [10.0 / 255.0, 44.0 / 255.0, 36.0 / 255.0, 0.96 * vis]
        } else if v.bypass_i > 0.15 {
            if is_chg12v {
                [46.0 / 255.0, 34.0 / 255.0, 14.0 / 255.0, 0.96 * vis]
            } else {
                [30.0 / 255.0, 41.0 / 255.0, 59.0 / 255.0, 0.96 * vis]
            }
        } else {
            [10.0 / 255.0, 15.0 / 255.0, 24.0 / 255.0, 0.92 * vis]
        };
        let cab_stroke = if v.supply_i > 0.15 {
            rgba(RGB_EMERALD_BRIGHT, vis)
        } else if v.bypass_i > 0.15 {
            rgba(
                if is_chg12v {
                    RGB_AMBER_WARM
                } else {
                    RGB_SILVER_BRIGHT
                },
                vis,
            )
        } else {
            [186.0 / 255.0, 206.0 / 255.0, 230.0 / 255.0, 0.44 * vis]
        };
        if cab_active {
            let glow_rgb = if v.supply_i > 0.15 {
                RGB_EMERALD
            } else {
                v.bypass_rgb
            };
            let glow_a = if v.supply_i > 0.15 { 0.32 } else { 0.26 };
            self.ribbons.push_radial_glow(
                cab_x,
                cab_y,
                cab_r + 18.0,
                0.055,
                rgba(glow_rgb, (glow_a * vis * day_boost).min(1.0)),
            );
        }
        self.ribbons.push_disc(cab_x, cab_y, cab_r, cab_fill);
        self.ribbons.push_arc_stroke(
            ArcGeom {
                center: (cab_x, cab_y),
                radius: cab_r,
                start_ang: 0.0,
                end_ang: TAU,
            },
            if cab_active { 2.6 } else { 1.6 },
            cab_stroke,
            20,
            false,
        );
        // Lightning bolt rendered as two crisp convex triangles
        let bolt_col = if v.supply_i > 0.15 {
            rgba(RGB_MINT_SOFT, vis)
        } else if v.bypass_i > 0.15 {
            if is_chg12v {
                rgba([254.0 / 255.0, 240.0 / 255.0, 138.0 / 255.0], vis)
            } else {
                rgba(RGB_WHITE, vis)
            }
        } else {
            [186.0 / 255.0, 206.0 / 255.0, 230.0 / 255.0, 0.55 * vis]
        };
        let bs = 1.10f32;
        self.ribbons.push_convex_poly(
            &[
                (cab_x + 3.5 * bs, cab_y - 12.0 * bs),
                (cab_x - 7.5 * bs, cab_y + 1.5 * bs),
                (cab_x + 0.5 * bs, cab_y + 1.5 * bs),
                (cab_x - 0.5 * bs, cab_y - 1.5 * bs),
            ],
            bolt_col,
        );
        self.ribbons.push_convex_poly(
            &[
                (cab_x - 3.5 * bs, cab_y + 12.0 * bs),
                (cab_x + 7.5 * bs, cab_y - 1.5 * bs),
                (cab_x - 0.5 * bs, cab_y - 1.5 * bs),
                (cab_x + 0.5 * bs, cab_y + 1.5 * bs),
            ],
            bolt_col,
        );
    }
}
