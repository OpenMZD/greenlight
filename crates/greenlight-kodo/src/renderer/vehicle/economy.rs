//! Vehicle Tab 2: Calm 2-column Fuel Economy stage (`Average` + `This Drive` left, `Current` right).

use core::fmt::Write;

use super::ieloop_streams::push_dfco_infinity;
use super::{
    RGB_AMBER_RIB, RGB_AMBER_WARM, RGB_EMERALD, RGB_ICE_LIGHT, RGB_MINT_SOFT, RGB_SKY_CYAN,
    RGB_SLATE_TEXT, VehicleStyle,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::BeamSpec;
use crate::state::{
    EconomyChartView, FuelEconomyUnit, KM_PER_MILE, KodoEngine, KodoFrameState, VehicleGear,
};
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

/// Derived fuel-economy figures shared across the upper 2-column stage and lower chart.
pub(super) struct EconomyMetrics {
    pub(super) unit: FuelEconomyUnit,
    pub(super) avg_opt: Option<f32>,
    pub(super) this_drive_opt: Option<f32>,
    pub(super) inst_opt: Option<f32>,
    pub(super) max_val: f32,
    pub(super) is_fuel_cut: bool,
    pub(super) above_avg: bool,
}

impl EconomyMetrics {
    fn from_frame(f: &KodoFrameState) -> Self {
        let tel = &f.vehicle.tel;
        let unit = f.vehicle.fuel_unit;
        let avg_opt = tel
            .cluster_avg_in_unit(unit)
            .or_else(|| tel.trip_avg_in_unit(unit));
        let this_drive_opt = tel.trip_avg_in_unit(unit);
        let is_fuel_cut = tel.skyline.instant_is_dfco;
        let inst_opt = tel.skyline.instant_in_unit(unit);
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
            this_drive_opt,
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
        let no_live_data = m.avg_opt.is_none()
            && m.this_drive_opt.is_none()
            && m.inst_opt.is_none()
            && !m.is_fuel_cut;
        let saved_stats = saved_recent_drives_summary(f, m.unit);

        if no_live_data {
            if let Some((last_v, mean_v)) = saved_stats {
                self.draw_economy_saved_only_summary(f, &m, last_v, mean_v, style);
                self.draw_economy_saved_only_header(engine, f, style);
                self.draw_economy_recent_drives(f, &m, style);
            } else {
                self.draw_economy_serene_empty(f, &m, style);
            }
            return;
        }

        self.draw_economy_hero_left(f, &m, style);
        self.draw_economy_current_right(f, &m, style);
        self.draw_economy_stage_header(engine, f, style);

        match f.vehicle.eco_chart_view {
            EconomyChartView::Skyline15Min => self.draw_economy_skyline(f, &m, style),
            EconomyChartView::RecentDrives => self.draw_economy_recent_drives(f, &m, style),
        }
    }

    fn draw_economy_serene_empty(
        &mut self,
        f: &KodoFrameState,
        m: &EconomyMetrics,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let sub_txt = match m.unit {
            FuelEconomyUnit::MpgUs | FuelEconomyUnit::MpgUk => {
                "Live MPG and 15-minute history appear automatically once underway."
            }
            FuelEconomyUnit::LPer100Km => {
                "Live L/100km and 15-minute history appear automatically once underway."
            }
            FuelEconomyUnit::KmPerL => {
                "Live km/L and 15-minute history appear automatically once underway."
            }
        };

        self.text.push_text(
            "Start driving for fuel economy",
            400.0,
            224.0,
            FontWeight::Medium,
            26.0,
            TextAlign::Center,
            rgba(RGB_WHITE, 0.94 * text_a),
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (400.0, 254.0),
            span_radius: 156.0,
            taper_power: 1.5,
            half_w: 2.6,
            falloff_rate: 1.4,
            color: [0.88, 0.94, 1.0, (0.24 * vis * day_boost).min(1.0)],
            steps: 20,
        });
        self.text.push_text(
            sub_txt,
            400.0,
            284.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Center,
            rgba(RGB_SLATE_TEXT, 0.78 * text_a),
        );
        if let Some(r_km) = f.vehicle.tel.estimated_range_km() {
            let dist_unit = if f.vehicle.imperial { "mi" } else { "km" };
            let r_disp = if f.vehicle.imperial {
                (r_km / KM_PER_MILE).round() as u32
            } else {
                r_km.round() as u32
            };
            self.str_buf.clear();
            let _ = write!(self.str_buf, "Range {r_disp} {dist_unit}");
            self.text.push_text(
                self.str_buf.as_str(),
                400.0,
                326.0,
                FontWeight::Regular,
                19.0,
                TextAlign::Center,
                rgba(RGB_SLATE_LIGHT, 0.70 * text_a),
            );
        }
    }

    fn draw_economy_saved_only_summary(
        &mut self,
        f: &KodoFrameState,
        m: &EconomyMetrics,
        last_v: f32,
        mean_v: f32,
        style: VehicleStyle,
    ) {
        let text_a = style.text_a;
        self.text.push_text(
            "Last Drive",
            58.0,
            104.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.78 * text_a),
        );
        self.str_buf.clear();
        let _ = write!(self.str_buf, "{last_v:.1}");
        let big_w = self
            .text
            .measure_width(self.str_buf.as_str(), FontWeight::Semibold, 62.0);
        self.text.push_text(
            self.str_buf.as_str(),
            58.0,
            156.0,
            FontWeight::Semibold,
            62.0,
            TextAlign::Left,
            rgba(RGB_WHITE, text_a),
        );
        self.text.push_text(
            m.unit.label(),
            58.0 + big_w + 10.0,
            170.0,
            FontWeight::Regular,
            22.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.84 * text_a),
        );

        self.str_buf.clear();
        if let Some(r_km) = f.vehicle.tel.estimated_range_km() {
            let dist_unit = if f.vehicle.imperial { "mi" } else { "km" };
            let r_disp = if f.vehicle.imperial {
                (r_km / KM_PER_MILE).round() as u32
            } else {
                r_km.round() as u32
            };
            let _ = write!(
                self.str_buf,
                "Recent Avg {mean_v:.1}  ·  Range {r_disp} {dist_unit}"
            );
        } else {
            let _ = write!(self.str_buf, "Recent Avg {mean_v:.1} {}", m.unit.label());
        }
        self.text.push_truncated(
            self.str_buf.as_str(),
            340.0,
            [58.0, 210.0],
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.82 * text_a),
        );

        let right_state = if f.vehicle.tel.powertrain.engine_rpm.is_some_and(|r| r > 0) {
            "Parked"
        } else {
            "Engine Off"
        };
        self.text.push_text(
            right_state,
            744.0,
            148.0,
            FontWeight::Medium,
            26.0,
            TextAlign::Right,
            rgba(RGB_SLATE_LIGHT, 0.86 * text_a),
        );
        self.text.push_text(
            "Saved drive history",
            744.0,
            182.0,
            FontWeight::Regular,
            19.0,
            TextAlign::Right,
            rgba(RGB_SLATE_TEXT, 0.72 * text_a),
        );
    }

    fn draw_economy_hero_left(
        &mut self,
        f: &KodoFrameState,
        m: &EconomyMetrics,
        style: VehicleStyle,
    ) {
        let tel = &f.vehicle.tel;
        let vis = style.vis;
        let text_a = style.text_a;

        // Calm label above monumental 62 px Cluster Average (aligned with Right `Current` at y=104)
        self.text.push_text(
            "Average",
            58.0,
            104.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.78 * text_a),
        );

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
            156.0,
            FontWeight::Semibold,
            62.0,
            TextAlign::Left,
            rgba(RGB_WHITE, text_a),
        );
        self.text.push_text(
            m.unit.label(),
            58.0 + big_w + 10.0,
            170.0,
            FontWeight::Regular,
            22.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.84 * text_a),
        );

        // Compact honest `This Drive X.X · Y mi` subtitle (capped <= 290 px -> >= 64 px obsidian gutter)
        self.str_buf.clear();
        let range_opt = tel.estimated_range_km();
        let dist_unit = if f.vehicle.imperial { "mi" } else { "km" };
        match (m.this_drive_opt, range_opt) {
            (Some(td), Some(r_km)) => {
                let r_disp = if f.vehicle.imperial {
                    (r_km / KM_PER_MILE).round() as u32
                } else {
                    r_km.round() as u32
                };
                let _ = write!(self.str_buf, "This Drive {td:.1}  ·  {r_disp} {dist_unit}");
            }
            (Some(td), None) => {
                let _ = write!(self.str_buf, "This Drive {td:.1} {}", m.unit.label());
            }
            (None, Some(r_km)) => {
                let r_disp = if f.vehicle.imperial {
                    (r_km / KM_PER_MILE).round() as u32
                } else {
                    r_km.round() as u32
                };
                let _ = write!(self.str_buf, "Range {r_disp} {dist_unit}");
            }
            (None, None) => {
                if let Some(km) = tel.trip_distance_km().filter(|&km| km >= 0.1) {
                    let d = if f.vehicle.imperial {
                        km / KM_PER_MILE
                    } else {
                        km
                    };
                    let _ = write!(self.str_buf, "This Drive {d:.1} {dist_unit}");
                }
            }
        }
        if !self.str_buf.as_str().is_empty() {
            self.text.push_truncated(
                self.str_buf.as_str(),
                290.0,
                [58.0, 210.0],
                FontWeight::Regular,
                20.0,
                TextAlign::Left,
                rgba(RGB_SLATE_TEXT, 0.82 * text_a),
            );
        }

        // Equipment-honest compact i-stop readiness dots ONLY when `tel.istop_equipped()` is true
        if tel.istop_equipped() {
            let mut sx = 58.0f32;
            self.text.push_text(
                "i-stop",
                sx,
                236.0,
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
                self.ribbons.push_disc(sx, 236.0, 3.8, dot_col);
                self.text.push_text(
                    lbl,
                    sx + 8.0,
                    236.0,
                    FontWeight::Regular,
                    18.0,
                    TextAlign::Left,
                    lbl_col,
                );
                sx += 8.0 + self.text.measure_width(lbl, FontWeight::Regular, 18.0) + 16.0;
            }
        }
    }

    fn draw_economy_current_right(
        &mut self,
        f: &KodoFrameState,
        m: &EconomyMetrics,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let (bx0, bx1, by) = (412.0f32, 744.0f32, 182.0f32);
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
            "Current",
            bx0,
            104.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.78 * text_a),
        );

        if m.is_fuel_cut || m.inst_opt.is_some() {
            let unit_lbl = m.unit.label();
            let uw = self.text.measure_width(unit_lbl, FontWeight::Medium, 22.0);
            self.text.push_text(
                unit_lbl,
                bx1,
                153.0,
                FontWeight::Medium,
                22.0,
                TextAlign::Right,
                if m.is_fuel_cut {
                    rgba(RGB_ICE_LIGHT, 0.88 * text_a)
                } else {
                    rgba(RGB_SLATE_TEXT, 0.82 * text_a)
                },
            );

            if m.is_fuel_cut && m.unit.higher_is_better() {
                push_dfco_infinity(&mut self.ribbons, (bx1 - uw - 28.0, 148.0), vis, day_boost);
            } else if m.is_fuel_cut {
                // Metric L/100km fuel-cut coast is strictly `0.0 L/100km`.
                self.text.push_text(
                    "0.0",
                    bx1 - uw - 10.0,
                    148.0,
                    FontWeight::Semibold,
                    34.0,
                    TextAlign::Right,
                    rgba(RGB_ICE_LIGHT, text_a),
                );
            } else if let Some(v) = m.inst_opt {
                self.str_buf.clear();
                let _ = write!(self.str_buf, "{v:.1}");
                let inst_col = if m.above_avg {
                    [134.0 / 255.0, 239.0 / 255.0, 172.0 / 255.0, text_a]
                } else {
                    rgba(RGB_AMBER_WARM, text_a)
                };
                self.text.push_text(
                    self.str_buf.as_str(),
                    bx1 - uw - 10.0,
                    148.0,
                    FontWeight::Semibold,
                    34.0,
                    TextAlign::Right,
                    inst_col,
                );
            }
        } else {
            let idle_lbl = if f.vehicle.tel.gear == VehicleGear::Park || f.vehicle.tel.parking_brake
            {
                "Parked"
            } else {
                "Idle"
            };
            self.text.push_text(
                idle_lbl,
                bx1,
                148.0,
                FontWeight::Medium,
                26.0,
                TextAlign::Right,
                rgba(RGB_SLATE_LIGHT, 0.80 * text_a),
            );
        }

        // Calibrated scale ticks (`0 / 30 / 60+` or metric), aligned with Left subtitle at y=210
        let ticks = m.unit.ticks();
        for (idx, u) in [0.0f32, 0.5, 1.0].into_iter().enumerate() {
            let tx = bx0 + u * (bx1 - bx0);
            self.ribbons.push_segment(
                (tx, by + 7.0),
                (tx, by + 13.0),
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
                by + 28.0,
                FontWeight::Regular,
                20.0,
                align,
                rgba(RGB_SLATE_LIGHT, 0.76 * text_a),
            );
        }

        // Clean single-pass horizontal silk bar + Average reference notch + tip bead
        self.ribbons
            .push_segment((bx0, by), (bx1, by), 5.0, [1.0, 1.0, 1.0, 0.16 * vis], true);
        if m.is_fuel_cut || m.inst_opt.is_some() {
            let rib_rgb = if m.is_fuel_cut {
                RGB_SKY_CYAN
            } else if m.above_avg {
                RGB_EMERALD
            } else {
                RGB_AMBER_RIB
            };
            if fx > bx0 + 1.0 {
                self.ribbons
                    .push_segment((bx0, by), (fx, by), 5.0, rgba(rib_rgb, vis), true);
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

fn saved_recent_drives_summary(f: &KodoFrameState, unit: FuelEconomyUnit) -> Option<(f32, f32)> {
    let mut last_v = None;
    let mut sum = 0.0f32;
    let mut count = 0u32;
    for e in f.vehicle.tel.recent_drives.as_slice() {
        if let Some(v) = unit.from_l_per_100km(e.l_per_100km) {
            last_v = Some(v);
            sum += v;
            count += 1;
        }
    }
    last_v.map(|last| (last, sum / (count.max(1) as f32)))
}
