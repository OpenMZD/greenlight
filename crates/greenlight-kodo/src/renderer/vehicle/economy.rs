//! Vehicle Tab 2: Fuel Economy upper hero readout, `i-stop` indicators, and Instant ribbon.

use core::fmt::Write;

use super::ieloop_streams::push_dfco_infinity;
use super::{
    RGB_AMBER_RIB, RGB_AMBER_WARM, RGB_EMERALD, RGB_ICE_LIGHT, RGB_MINT_SOFT, RGB_SKY_CYAN,
    RGB_SLATE_TEXT, VehicleStyle,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::state::{EconomyChartView, FuelEconomyUnit, KM_PER_MILE, KodoEngine, KodoFrameState};
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

/// Derived fuel-economy figures shared across the upper stage and lower chart.
pub(super) struct EconomyMetrics {
    pub(super) unit: FuelEconomyUnit,
    pub(super) avg_opt: Option<f32>,
    pub(super) trip_a_opt: Option<f32>,
    pub(super) inst_opt: Option<f32>,
    pub(super) max_val: f32,
    pub(super) is_fuel_cut: bool,
    pub(super) above_avg: bool,
}

impl EconomyMetrics {
    fn from_frame(f: &KodoFrameState) -> Self {
        let tel = &f.vehicle_tel;
        let unit = f.vehicle_fuel_unit;
        let avg_opt = tel
            .cluster_avg_in_unit(unit)
            .or_else(|| tel.trip_avg_in_unit(unit));
        let trip_a_opt = tel.trip_avg_in_unit(unit);
        let is_fuel_cut = tel.skyline.instant_is_dfco;
        let inst_opt = if is_fuel_cut {
            None
        } else {
            tel.skyline
                .instant_l_per_100km
                .and_then(|l100| unit.from_l_per_100km(l100))
        };
        let above_avg = is_fuel_cut
            || match (inst_opt, avg_opt) {
                (Some(inst), Some(avg)) => {
                    if unit.higher_is_better() {
                        inst >= avg
                    } else {
                        inst <= avg
                    }
                }
                _ => true,
            };
        Self {
            unit,
            avg_opt,
            trip_a_opt,
            inst_opt,
            max_val: unit.ribbon_max(),
            is_fuel_cut,
            above_avg,
        }
    }
}

impl KodoRenderer {
    pub(super) fn draw_vehicle_economy_tab(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        style: VehicleStyle,
    ) {
        let m = EconomyMetrics::from_frame(f);

        // Subtle atmospheric obsidian aura behind hero MPG & skyline (`180, 175`)
        let aura_rgb = if m.is_fuel_cut {
            RGB_SKY_CYAN
        } else {
            RGB_EMERALD
        };
        self.ribbons.push_gaussian_aura(
            180.0,
            175.0,
            170.0,
            120.0,
            rgba(aura_rgb, (0.13 * style.vis * style.day_boost).min(1.0)),
        );

        self.draw_economy_hero_left(f, &m, style);
        self.draw_economy_instant_ribbon(&m, style);
        self.draw_economy_stage_header(engine, f, style);

        match f.vehicle_eco_chart_view {
            EconomyChartView::Skyline15Min => self.draw_economy_skyline(f, &m, style),
            EconomyChartView::RecentDrives => self.draw_economy_recent_drives(f, &m, style),
        }
    }

    fn draw_economy_hero_left(
        &mut self,
        f: &KodoFrameState,
        m: &EconomyMetrics,
        style: VehicleStyle,
    ) {
        let tel = &f.vehicle_tel;
        let vis = style.vis;
        let text_a = style.text_a;

        // Monumental 62 px Drive Average + unit + Range · Trip A
        self.str_buf.clear();
        if let Some(avg) = m.avg_opt {
            let _ = write!(self.str_buf, "{avg:.1}");
        } else {
            let _ = write!(self.str_buf, "--.-");
        }
        let big_w = self
            .text
            .measure_width(self.str_buf.as_str(), FontWeight::Semibold, 62.0);
        self.text.push_text(
            self.str_buf.as_str(),
            58.0,
            166.0,
            FontWeight::Semibold,
            62.0,
            TextAlign::Left,
            rgba(RGB_WHITE, text_a),
        );
        self.text.push_text(
            m.unit.label(),
            58.0 + big_w + 10.0,
            180.0,
            FontWeight::Regular,
            22.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.84 * text_a),
        );

        // Honest Range · Trip A subtitle
        self.str_buf.clear();
        let range_opt = tel.estimated_range_km();
        let dist_unit = if f.vehicle_imperial { "mi" } else { "km" };
        match (range_opt, m.trip_a_opt) {
            (Some(r_km), Some(ta)) => {
                let r_disp = if f.vehicle_imperial {
                    (r_km / KM_PER_MILE).round() as u32
                } else {
                    r_km.round() as u32
                };
                let _ = write!(
                    self.str_buf,
                    "Range {r_disp} {dist_unit}  ·  Trip A {ta:.1}"
                );
            }
            (Some(r_km), None) => {
                let r_disp = if f.vehicle_imperial {
                    (r_km / KM_PER_MILE).round() as u32
                } else {
                    r_km.round() as u32
                };
                let _ = write!(self.str_buf, "Range {r_disp} {dist_unit}");
            }
            (None, Some(ta)) => {
                let _ = write!(self.str_buf, "Trip A {ta:.1} {}", m.unit.label());
            }
            (None, None) => {
                if let Some(km) = tel.trip_distance_km() {
                    let d = if f.vehicle_imperial {
                        km / KM_PER_MILE
                    } else {
                        km
                    };
                    let _ = write!(self.str_buf, "Trip {d:.1} {dist_unit}");
                } else {
                    let _ = write!(self.str_buf, "Range --  ·  Trip A --");
                }
            }
        }
        self.text.push_truncated(
            self.str_buf.as_str(),
            306.0,
            58.0,
            222.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.78 * text_a),
        );

        // Equipment-honest compact i-stop readiness dots ONLY when `tel.istop_equipped()` is true
        if tel.istop_equipped() {
            let mut sx = 58.0f32;
            self.text.push_text(
                "i-stop",
                sx,
                246.0,
                FontWeight::Regular,
                18.0,
                TextAlign::Left,
                rgba(RGB_SLATE_TEXT, 0.68 * text_a),
            );
            sx += self.text.measure_width("i-stop", FontWeight::Regular, 18.0) + 14.0;
            let items = [
                ("Eng", tel.istop_engine_ready()),
                ("Bat", tel.istop_battery_ready()),
                ("A/C", tel.istop_ac_ready()),
            ];
            for (lbl, ready) in items {
                let ok = ready == Some(true);
                let dot_col = if ok {
                    rgba(RGB_EMERALD, vis)
                } else {
                    rgba(RGB_SLATE_LIGHT, 0.45 * vis)
                };
                let lbl_col = if ok {
                    rgba(RGB_MINT_SOFT, 0.90 * text_a)
                } else {
                    rgba(RGB_SLATE_LIGHT, 0.66 * text_a)
                };
                self.ribbons.push_disc(sx, 246.0, 3.8, dot_col);
                self.text.push_text(
                    lbl,
                    sx + 8.0,
                    246.0,
                    FontWeight::Regular,
                    18.0,
                    TextAlign::Left,
                    lbl_col,
                );
                sx += 8.0 + self.text.measure_width(lbl, FontWeight::Regular, 18.0) + 16.0;
            }
        }
    }

    fn draw_economy_instant_ribbon(&mut self, m: &EconomyMetrics, style: VehicleStyle) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let (bx0, bx1, by) = (378.0f32, 744.0f32, 186.0f32);
        let inst_norm = if m.is_fuel_cut {
            if m.unit.higher_is_better() { 1.0 } else { 0.0 }
        } else {
            m.inst_opt
                .map(|v| (v / m.max_val).clamp(0.0, 1.0))
                .unwrap_or(0.0)
        };
        let avg_norm = m.avg_opt.map(|v| (v / m.max_val).clamp(0.0, 1.0));
        let fx = bx0 + inst_norm * (bx1 - bx0);

        self.text.push_text(
            "Instant",
            bx0,
            146.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.80 * text_a),
        );
        let unit_lbl = m.unit.label();
        let uw = self.text.measure_width(unit_lbl, FontWeight::Medium, 22.0);
        self.text.push_text(
            unit_lbl,
            bx1,
            148.0,
            FontWeight::Medium,
            22.0,
            TextAlign::Right,
            if m.is_fuel_cut {
                rgba(RGB_ICE_LIGHT, 0.88 * text_a)
            } else {
                rgba(RGB_SLATE_TEXT, 0.80 * text_a)
            },
        );

        if m.is_fuel_cut && m.unit.higher_is_better() {
            push_dfco_infinity(&mut self.ribbons, (bx1 - uw - 28.0, 146.0), vis, day_boost);
        } else if m.is_fuel_cut {
            // Metric L/100km fuel-cut coast is strictly `0.0 L/100km`.
            self.text.push_text(
                "0.0",
                bx1 - uw - 10.0,
                146.0,
                FontWeight::Semibold,
                28.0,
                TextAlign::Right,
                rgba(RGB_ICE_LIGHT, text_a),
            );
        } else {
            self.str_buf.clear();
            if let Some(v) = m.inst_opt {
                let _ = write!(self.str_buf, "{v:.1}");
            } else {
                let _ = write!(self.str_buf, "--.-");
            }
            let inst_col = if m.inst_opt.is_none() {
                rgba(RGB_SLATE_LIGHT, 0.72 * text_a)
            } else if m.above_avg {
                [134.0 / 255.0, 239.0 / 255.0, 172.0 / 255.0, text_a]
            } else {
                rgba(RGB_AMBER_WARM, text_a)
            };
            self.text.push_text(
                self.str_buf.as_str(),
                bx1 - uw - 10.0,
                146.0,
                FontWeight::Semibold,
                28.0,
                TextAlign::Right,
                inst_col,
            );
        }

        // Calibrated scale ticks (`0 / 30 / 60+` or metric)
        let ticks = m.unit.ticks();
        for (idx, u) in [0.0f32, 0.5, 1.0].into_iter().enumerate() {
            let tx = bx0 + u * (bx1 - bx0);
            self.ribbons.push_segment(
                (tx, by + 8.0),
                (tx, by + 14.0),
                1.2,
                [1.0, 1.0, 1.0, 0.24 * vis],
                false,
            );
            let align = match idx {
                0 => TextAlign::Left,
                1 => TextAlign::Center,
                _ => TextAlign::Right,
            };
            self.text.push_text(
                ticks[idx],
                tx,
                by + 31.0,
                FontWeight::Regular,
                20.0,
                align,
                rgba(RGB_SLATE_LIGHT, 0.74 * text_a),
            );
        }

        // Base track + living efficiency ribbon + Drive Average notch + tip bead
        self.ribbons
            .push_segment((bx0, by), (bx1, by), 4.8, [1.0, 1.0, 1.0, 0.16 * vis], true);
        if m.is_fuel_cut || m.inst_opt.is_some() {
            let rib_rgb = if m.is_fuel_cut {
                RGB_SKY_CYAN
            } else if m.above_avg {
                RGB_EMERALD
            } else {
                RGB_AMBER_RIB
            };
            if fx > bx0 + 1.0 {
                let glow_col = rgba(rib_rgb, (0.28 * vis * day_boost).min(1.0));
                self.ribbons.begin_path(bx0, by, glow_col);
                self.ribbons.path_line_to(fx, by, glow_col);
                self.ribbons.stroke_path_glow(10.0, 0.24, false);
                self.ribbons
                    .push_segment((bx0, by), (fx, by), 4.8, rgba(rib_rgb, vis), true);
            } else if m.is_fuel_cut {
                self.ribbons.push_radial_glow(
                    fx,
                    by,
                    12.0,
                    0.22,
                    rgba(RGB_SKY_CYAN, (0.45 * vis * day_boost).min(1.0)),
                );
            }
            self.ribbons.push_disc(fx, by, 5.2, rgba(RGB_WHITE, vis));
        }
        if let Some(an) = avg_norm {
            let avg_x = bx0 + an * (bx1 - bx0);
            self.ribbons.push_segment(
                (avg_x, by - 10.0),
                (avg_x, by + 10.0),
                2.0,
                [1.0, 1.0, 1.0, 0.85 * vis],
                true,
            );
        }
    }
}
