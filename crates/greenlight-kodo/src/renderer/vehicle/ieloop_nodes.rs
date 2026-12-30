// SPDX-License-Identifier: GPL-3.0-or-later
//! Vehicle Tab 1 Concept B linear 4-node power spine (`ALT`, `EDLC Cap`, `12V Battery`, `Load`).

use core::fmt::Write;
use std::f32::consts::{PI, TAU};

use super::ieloop::IeloopVisual;
use super::ieloop_battery::{BATT_CX, BATT_X0, BATT_X1, BATT_Y0, IELOOP_RESISTOR_PTS};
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
use crate::renderer::geometry::{ArcGeom, Pt};
use crate::state::KodoFrameState;
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

/// Concept B 4-node horizontal spine geometry (800x480 logical pixels).
pub(crate) const IELOOP_SPINE_Y: f32 = 234.0;
pub(crate) const IELOOP_ALT_CX: f32 = 224.0;
pub(crate) const IELOOP_ALT_R: f32 = 24.0;
pub(crate) const IELOOP_CAP_CX: f32 = 354.0;
pub(crate) const IELOOP_CAP_R: f32 = 64.0;
pub(crate) const IELOOP_CAP_RING_THICK: f32 = 7.0;
pub(crate) const IELOOP_CAP_PCT_FONT_PX: f32 = 34.0;
pub(crate) const IELOOP_CAP_PCT_100_FONT_PX: f32 = 31.0;

/// Select the inner CAP percentage font size so 1-2 digit readouts (`0%..=99%`, `"--%"`) render
/// boldly at `34 px` while 4-character `"100%"` steps to `31 px` (`~95 px` width inside the
/// `106 px` clear ring diameter) with crisp breathing room.
#[inline]
pub(crate) const fn ieloop_cap_pct_font_px(cap_pct: Option<u8>) -> f32 {
    match cap_pct {
        Some(p) if p >= 100 => IELOOP_CAP_PCT_100_FONT_PX,
        _ => IELOOP_CAP_PCT_FONT_PX,
    }
}
pub(crate) const IELOOP_LOAD_CX: f32 = 598.0;
pub(crate) const IELOOP_LOAD_R: f32 = 25.0;
pub(crate) const IELOOP_BYPASS_ARC_START: Pt = (
    IELOOP_ALT_CX + IELOOP_ALT_R * 0.62,
    IELOOP_SPINE_Y - IELOOP_ALT_R * 0.78,
);
pub(crate) const IELOOP_BYPASS_ARC_CTRL: Pt = (362.0, 74.0);
pub(crate) const IELOOP_BYPASS_ARC_END: Pt = (BATT_CX - 10.0, BATT_Y0 - 1.0);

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
        let (alt_x, alt_y, alt_r) = (IELOOP_ALT_CX, IELOOP_SPINE_Y, IELOOP_ALT_R);
        let (cap_x, cap_y, cap_r, ring_thick) = (
            IELOOP_CAP_CX,
            IELOOP_SPINE_Y,
            IELOOP_CAP_R,
            IELOOP_CAP_RING_THICK,
        );
        let (load_x, load_y, load_r) = (IELOOP_LOAD_CX, IELOOP_SPINE_Y, IELOOP_LOAD_R);

        let rest_a = if v.is_cap_bypassed() {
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

        // 1. Wheel -> ALT conduit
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
        // 2. ALT -> CAP conduit (248.0 -> 289.0; dark when bypassed by Stage 1 dir_rly == 1)
        push_energy_stream(
            &mut self.ribbons,
            &EnergyStreamSpec {
                start: (alt_x + alt_r, alt_y),
                end: (cap_x - cap_r - 1.0, cap_y),
                rgb: RGB_SKY_CYAN,
                intensity: v.cap_regen_i,
                flow_px: tel.regen_flow_px,
                rest_alpha: rest_a,
            },
            vis,
            day_boost,
        );
        // 3. CAP -> 12V Battery conduit (419.0 -> 461.0)
        push_energy_stream(
            &mut self.ribbons,
            &EnergyStreamSpec {
                start: (cap_x + cap_r + 1.0, cap_y),
                end: (BATT_X0, cap_y),
                rgb: RGB_EMERALD,
                intensity: v.supply_i,
                flow_px: tel.supply_flow_px,
                rest_alpha: rest_a,
            },
            vis,
            day_boost,
        );
        // 4. 12V Battery -> Load conduit (529.0 -> 573.0)
        let batt_load_rgb = if v.is_cap_bypassed() {
            v.bypass_rgb
        } else {
            RGB_EMERALD
        };
        let batt_load_i = if v.is_cap_bypassed() {
            v.bypass_i
        } else if !v.is_engine_off() {
            v.supply_i.max(0.55)
        } else {
            0.0
        };
        let bypass_flow_px = if v.is_bypass_regen() {
            tel.regen_flow_px
        } else {
            tel.supply_flow_px
        };
        push_energy_stream(
            &mut self.ribbons,
            &EnergyStreamSpec {
                start: (BATT_X1, load_y),
                end: (load_x - load_r, load_y),
                rgb: batt_load_rgb,
                intensity: batt_load_i,
                flow_px: bypass_flow_px,
                rest_alpha: rest_a,
            },
            vis,
            day_boost,
        );
        // 5. Overhead Direct-Connect Bypass Relay arch (ALT -> 12V top deck, vaulting over CAP)
        push_bypass_arc_stream(
            &mut self.ribbons,
            &BypassArcSpec {
                start: IELOOP_BYPASS_ARC_START,
                ctrl: IELOOP_BYPASS_ARC_CTRL,
                end: IELOOP_BYPASS_ARC_END,
                rgb: v.bypass_rgb,
                intensity: v.bypass_i,
                flow_px: bypass_flow_px,
            },
            vis,
            day_boost,
        );

        // Soft dark obsidian cushion halos when hovering over the 3D side-profile vehicle
        // (radii tightly trimmed around each node rim to save ~11.5k blended exp() pixels on GC2000).
        if self.vehicle_3d_active_frame().is_some() {
            let scrim_a = 0.78 * vis;
            self.ribbons
                .push_radial_glow(alt_x, alt_y, 32.0, 0.072, [0.0, 0.0, 0.0, scrim_a]);
            self.ribbons
                .push_radial_glow(cap_x, cap_y, 72.0, 0.044, [0.0, 0.0, 0.0, 0.84 * vis]);
            self.ribbons
                .push_radial_glow(BATT_CX, alt_y, 42.0, 0.060, [0.0, 0.0, 0.0, 0.82 * vis]);
            self.ribbons
                .push_radial_glow(load_x, load_y, 32.0, 0.072, [0.0, 0.0, 0.0, scrim_a]);
        }

        self.draw_ieloop_alt_node((alt_x, alt_y), alt_r, v, style);
        self.draw_ieloop_cap_node(f, (cap_x, cap_y), cap_r, ring_thick, v, style);
        self.draw_ieloop_batt_node(f, v, style);
        self.draw_ieloop_load_node((load_x, load_y), load_r, v, style);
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
        let is_regen = v.is_regen();
        let is_direct = v.is_direct();
        let is_chg12v = v.is_chg12v();

        let alt_fill = if is_regen {
            [14.0 / 255.0, 42.0 / 255.0, 68.0 / 255.0, vis]
        } else if is_direct {
            if is_chg12v {
                [46.0 / 255.0, 34.0 / 255.0, 14.0 / 255.0, vis]
            } else {
                [30.0 / 255.0, 41.0 / 255.0, 59.0 / 255.0, vis]
            }
        } else {
            [6.0 / 255.0, 9.0 / 255.0, 14.0 / 255.0, vis]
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
        self.ribbons.push_disc(alt_x, alt_y, alt_r, alt_fill);
        self.ribbons.push_arc_stroke(
            ArcGeom {
                center: (alt_x, alt_y),
                radius: alt_r,
                start_ang: 0.0,
                end_ang: TAU,
            },
            if is_regen || is_direct { 2.4 } else { 1.5 },
            alt_stroke,
            24,
            false,
        );
        self.text.push_text(
            "ALT",
            alt_x,
            alt_y + 0.5,
            FontWeight::Semibold,
            19.5,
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
        let is_cap_regen = v.is_cap_regen();
        let is_supply = v.is_supply();
        let is_cap_bypassed = v.is_cap_bypassed();
        let is_engine_off = v.is_engine_off();
        let is_cold = v.is_cold;
        let cap_frac = v.cap_frac;
        let cap_pct_opt = f
            .vehicle
            .tel
            .stability
            .display_cap_pct()
            .or_else(|| f.vehicle.tel.cap_soc_pct());

        let cap_rgb = if is_cap_regen {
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
            [6.0 / 255.0, 9.0 / 255.0, 14.0 / 255.0, vis],
        );
        if is_cold {
            self.ribbons.push_radial_glow(
                cap_x,
                cap_y,
                cap_r - ring_thick - 2.0,
                0.030,
                rgba(RGB_ICE_FROST, (0.16 * vis * day_boost).min(1.0)),
            );
        } else if cap_frac > 0.02 && !is_cap_bypassed && !is_engine_off {
            self.ribbons.push_radial_glow(
                cap_x,
                cap_y,
                cap_r - ring_thick - 2.0,
                0.028,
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
            push_kodo_snowflake(&mut self.ribbons, (cap_x, cap_y), 26.5, vis, day_boost);
        } else {
            self.str_buf.clear();
            if let Some(pct) = cap_pct_opt {
                let _ = write!(self.str_buf, "{pct}%");
            } else {
                let _ = write!(self.str_buf, "--%");
            }
            let pct_col = if is_cap_bypassed || is_engine_off {
                rgba(RGB_SLATE_TEXT, 0.70 * text_a)
            } else {
                rgba(RGB_WHITE, text_a)
            };
            self.text.push_text(
                self.str_buf.as_str(),
                cap_x,
                cap_y + 1.0,
                FontWeight::Semibold,
                ieloop_cap_pct_font_px(cap_pct_opt),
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
        let is_cap_regen = v.is_cap_regen();
        let is_supply = v.is_supply();
        let is_cap_bypassed = v.is_cap_bypassed();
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
        } else if is_cap_bypassed {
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
                8,
                false,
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
                    self.ribbons.push_arc_stroke(
                        fill_arc,
                        ring_thick,
                        rgba(cap_rgb, (0.94 * vis * day_boost).min(1.0)),
                        8,
                        false,
                    );
                }
            }
        }
        if let Some(tip_ang) = tip_end_angle
            && cap_frac > 0.02
            && cap_frac < 0.995
            && (is_cap_regen || is_supply)
        {
            let (ts, tc) = tip_ang.sin_cos();
            let tx = cap_x + tc * ring_r;
            let ty = cap_y + ts * ring_r;
            self.ribbons
                .push_disc(tx, ty, 3.6, rgba(cap_bright, 0.94 * vis));
        }
    }

    fn draw_ieloop_load_node(
        &mut self,
        center: (f32, f32),
        load_r: f32,
        v: &IeloopVisual,
        style: VehicleStyle,
    ) {
        let (cab_x, cab_y) = center;
        let vis = style.vis;
        let is_chg12v = v.is_chg12v();
        let is_bypass_regen = v.is_bypass_regen();
        let is_direct = v.is_direct();
        let is_engine_off = v.is_engine_off();
        let load_supply_active = !is_direct && !is_bypass_regen && !is_engine_off;
        let load_active = v.supply_i > 0.15 || v.bypass_i > 0.15 || !is_engine_off;

        let load_fill = if is_bypass_regen {
            [14.0 / 255.0, 42.0 / 255.0, 68.0 / 255.0, vis]
        } else if load_supply_active {
            [10.0 / 255.0, 44.0 / 255.0, 36.0 / 255.0, vis]
        } else if is_direct {
            if is_chg12v {
                [46.0 / 255.0, 34.0 / 255.0, 14.0 / 255.0, vis]
            } else {
                [30.0 / 255.0, 41.0 / 255.0, 59.0 / 255.0, vis]
            }
        } else {
            [6.0 / 255.0, 9.0 / 255.0, 14.0 / 255.0, vis]
        };
        let load_stroke = if is_bypass_regen {
            rgba(RGB_SKY_BRIGHT, vis)
        } else if load_supply_active {
            rgba(RGB_EMERALD_BRIGHT, vis)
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
        self.ribbons.push_disc(cab_x, cab_y, load_r, load_fill);
        self.ribbons.push_arc_stroke(
            ArcGeom {
                center: (cab_x, cab_y),
                radius: load_r,
                start_ang: 0.0,
                end_ang: TAU,
            },
            if load_active { 2.4 } else { 1.5 },
            load_stroke,
            24,
            false,
        );

        // L0 IEEE/ANSI zig-zag electric load resistor: 9 round-capped segments eliminate acute
        // hairpin miter pinching cleanly with zero heap allocations.
        let res_col = if is_bypass_regen {
            rgba(RGB_ICE_LIGHT, vis)
        } else if load_supply_active {
            rgba(RGB_MINT_SOFT, vis)
        } else if is_direct {
            if is_chg12v {
                rgba(RGB_AMBER_WARM, vis)
            } else {
                rgba(RGB_WHITE, vis)
            }
        } else {
            [186.0 / 255.0, 206.0 / 255.0, 230.0 / 255.0, 0.50 * vis]
        };
        for seg in IELOOP_RESISTOR_PTS.windows(2) {
            self.ribbons.push_segment(
                (cab_x + seg[0].0, cab_y + seg[0].1),
                (cab_x + seg[1].0, cab_y + seg[1].1),
                2.3,
                res_col,
                true,
            );
        }
    }
}
