//! Vehicle Tab 3: Maintenance summary rows, top-down chassis layout, and Warnings entry row.

use core::fmt::Write;

use super::chassis_art::{
    ChassisArtSpec, MaintLifeBarSpec, push_maint_life_bar, push_top_down_mazda_chassis,
};
use super::{
    RGB_AMBER_WARM, RGB_CRIMSON_TEXT, RGB_SKY_BRIGHT, RGB_SLATE_DIM, RGB_SLATE_TEXT, VehicleStyle,
    maint_palette, tone_rgb, write_commas,
};
use crate::layout::{VEHICLE_MAINT_DIVIDER_X, VEHICLE_MAINT_WARNINGS_ROW, vehicle_maint_row_y};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{BeamSpec, StackStr};
use crate::renderer::telltales::{push_telltale_icon, warning_severity_palette};
use crate::renderer::vehicle_3d::{
    push_3d_lamp_blooms, push_3d_oil_engine_bars, push_maint_3d_seam_scrim,
};
use crate::renderer::{KodoRenderer, day_mix};
use crate::state::{
    KM_PER_MILE, KodoEngine, KodoFrameState, MaintenanceHealth, MaintenanceServiceEval,
    MaintenanceServiceId, VehicleZone, WarningIconKind,
};
use crate::tokens::{FONT_BODY_LG, FONT_CTA, RGB_SLATE_LIGHT, RGB_TEXT_ROW, RGB_WHITE, rgba};

/// Format `(big, sub, status)` for one `MaintenanceServiceEval` with zero heap allocations.
pub(super) fn format_maint_eval(
    ev: &MaintenanceServiceEval,
    imperial: bool,
    big: &mut StackStr<24>,
    sub: &mut StackStr<48>,
    unit_tag: &mut &'static str,
) {
    big.clear();
    sub.clear();
    *unit_tag = "";
    if !ev.enabled {
        let _ = write!(big, "Off");
        let _ = write!(sub, "Reminder disabled");
        return;
    }
    if ev.flexible_oil {
        if let Some(p) = ev.oil_life_pct {
            let _ = write!(big, "{p}%");
        } else {
            let _ = write!(big, "--%");
        }
        let _ = write!(sub, "Flexible Oil Life");
        *unit_tag = match ev.health {
            MaintenanceHealth::Overdue => "Due",
            MaintenanceHealth::DueSoon => "Due soon",
            _ => "",
        };
        return;
    }
    let dist_u = if imperial { "mi" } else { "km" };
    let int_disp = if imperial {
        ((ev.interval_km as f32) / KM_PER_MILE / 50.0).round() as u32 * 50
    } else {
        ((ev.interval_km as f32) / 100.0).round() as u32 * 100
    };
    if ev.health == MaintenanceHealth::Overdue {
        let _ = write!(big, "0 {dist_u}");
        *unit_tag = "Due";
        if ev.remaining_days.is_some_and(|d| d <= 0) {
            let _ = write!(sub, "Time & distance due");
        } else {
            let _ = write!(sub, "Interval ");
            write_commas(sub, int_disp);
            let _ = write!(sub, " {dist_u}");
        }
        return;
    }
    if let Some(rem_km) = ev.remaining_km {
        let rem_disp = if imperial {
            ((rem_km.max(0) as f32) / KM_PER_MILE).round() as u32
        } else {
            rem_km.max(0) as u32
        };
        write_commas(big, rem_disp);
        let _ = write!(big, " {dist_u}");
    } else {
        write_commas(big, int_disp);
        let _ = write!(big, " {dist_u}");
    }
    if let Some(rem_d) = ev.remaining_days {
        let mo = ((rem_d.max(0) + 15) / 30).max(0);
        if mo >= 1 {
            let _ = write!(sub, "{mo} mo left  ·  of ");
        } else {
            let _ = write!(sub, "{} d left  ·  of ", rem_d.max(0));
        }
        write_commas(sub, int_disp);
        let _ = write!(sub, " {dist_u}");
    } else if ev.interval_months > 0 {
        let _ = write!(sub, "{} mo  ·  of ", ev.interval_months);
        write_commas(sub, int_disp);
        let _ = write!(sub, " {dist_u}");
    } else {
        let _ = write!(sub, "of ");
        write_commas(sub, int_disp);
        let _ = write!(sub, " {dist_u}");
    }
    if ev.health == MaintenanceHealth::DueSoon {
        *unit_tag = "Due soon";
    }
}

impl KodoRenderer {
    pub(super) fn draw_vehicle_maintenance_tab(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        style: VehicleStyle,
    ) {
        let tel = &f.vehicle.tel;
        let evals = [
            tel.evaluate_maint_service(MaintenanceServiceId::Oil),
            tel.evaluate_maint_service(MaintenanceServiceId::Tires),
            tel.evaluate_maint_service(MaintenanceServiceId::Scheduled),
        ];
        let focus_idx = f.vehicle.maint_focus_row.min(VEHICLE_MAINT_WARNINGS_ROW);
        let focus_eval = &evals[focus_idx.min(2)];
        let warnings_focus = (!f.vehicle.maint_editing && focus_idx == VEHICLE_MAINT_WARNINGS_ROW)
            .then(|| {
                let warn_rgb = f
                    .warnings
                    .highest_severity
                    .map_or(RGB_SLATE_LIGHT, |s| warning_severity_palette(s).0);
                (warn_rgb, !f.warnings.is_empty())
            });

        // 1. Left Half: Generic GLES2 3D vehicle stage + tracked overlays when depth16 is active,
        //    automatically falling back to 2D top-down BM Mazda3 chassis vector art otherwise.
        if let Some(v3d) = self.vehicle_3d_active_frame() {
            push_3d_lamp_blooms(&mut self.ribbons, &v3d, f, style.day_boost);
            push_3d_oil_engine_bars(&mut self.ribbons, &v3d, f, style.day_boost);
            push_maint_3d_seam_scrim(&mut self.ribbons, style.vis);
        } else if !self.vehicle_3d_uses_3d_pipeline(f) {
            push_top_down_mazda_chassis(
                &mut self.ribbons,
                &ChassisArtSpec {
                    center: (180.0, 274.0),
                    scale: 0.88,
                    eval: focus_eval,
                    warnings_focus,
                    time_s: f.time_s,
                    reset_wave: f.vehicle.maint_reset_wave,
                },
                style.vis,
                style.day_boost,
            );
        }

        // Equipment-honest Electronic Oil Level Sensor readout ONLY when `ols_variant > 0`
        if tel.oil_level_sensor_equipped() {
            let (lvl_txt, lvl_tone) = tel.oil_level_status();
            self.str_buf.clear();
            let _ = write!(self.str_buf, "Oil Level  ·  {lvl_txt}");
            self.text.push_text(
                self.str_buf.as_str(),
                180.0,
                446.0,
                FontWeight::Regular,
                18.0,
                TextAlign::Center,
                rgba(tone_rgb(lvl_tone), 0.88 * style.text_a),
            );
        }

        // 2. Subtle vertical light seam (`x = 344, y = 114..446`)
        self.ribbons.push_tapered_v_beam(BeamSpec {
            center: (VEHICLE_MAINT_DIVIDER_X, 280.0),
            span_radius: 166.0,
            taper_power: 1.5,
            half_w: 1.8,
            falloff_rate: 1.4,
            color: [1.0, 1.0, 1.0, 0.14 * style.vis],
            steps: 20,
        });

        if !f.vehicle.maint_editing {
            self.draw_maint_summary_rows(f, &evals, focus_idx, style);
        } else {
            self.draw_maint_inline_editor(engine, f, focus_eval, style);
        }
    }

    fn draw_maint_summary_rows(
        &mut self,
        f: &KodoFrameState,
        evals: &[MaintenanceServiceEval; 3],
        focus_idx: usize,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let in_actions = f.vehicle.zone == VehicleZone::Actions;
        let row_dim = day_mix(0.84, 0.92, f.day_w);
        let hair_a = 0.055 * vis * day_boost;
        let mut big_buf = StackStr::<24>::new();
        let mut sub_buf = StackStr::<48>::new();
        let mut status_tag = "";

        for (i, ev) in evals.iter().enumerate() {
            let y = vehicle_maint_row_y(i);
            // Single-focus rule: zero Maintenance rows highlight while focus is on top-bar Tabs.
            let foc = in_actions && i == focus_idx;
            let pal = maint_palette(ev.health);
            format_maint_eval(
                ev,
                f.vehicle.imperial,
                &mut big_buf,
                &mut sub_buf,
                &mut status_tag,
            );

            // Whisper-fine Settings-style horizon hairline between summary rows (strictly right of x=344).
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (559.0, y + 44.0),
                span_radius: 104.0,
                taper_power: 1.55,
                half_w: 2.4,
                falloff_rate: 1.45,
                color: [0.88, 0.93, 1.0, hair_a],
                steps: 16,
            });

            self.text.push_text(
                ev.id.title(),
                368.0,
                y - 12.0,
                if foc {
                    FontWeight::Medium
                } else {
                    FontWeight::Regular
                },
                if foc { FONT_CTA } else { FONT_BODY_LG },
                TextAlign::Left,
                if foc {
                    rgba(RGB_WHITE, text_a)
                } else {
                    rgba(RGB_TEXT_ROW, row_dim * text_a)
                },
            );

            let big_col = match ev.health {
                MaintenanceHealth::Overdue => rgba(RGB_CRIMSON_TEXT, text_a),
                MaintenanceHealth::DueSoon => rgba(RGB_AMBER_WARM, text_a),
                _ if foc => rgba(RGB_WHITE, text_a),
                _ => rgba(RGB_TEXT_ROW, row_dim * text_a),
            };
            self.text.push_text(
                big_buf.as_str(),
                750.0,
                y - 12.0,
                if foc {
                    FontWeight::Medium
                } else {
                    FontWeight::Regular
                },
                if foc { FONT_CTA } else { FONT_BODY_LG },
                TextAlign::Right,
                big_col,
            );

            self.text.push_truncated(
                sub_buf.as_str(),
                286.0,
                [368.0, y + 14.0],
                FontWeight::Regular,
                19.0,
                TextAlign::Left,
                rgba(RGB_SLATE_TEXT, (if foc { 0.86 } else { 0.68 }) * text_a),
            );

            if !status_tag.is_empty() {
                self.text.push_text(
                    status_tag,
                    750.0,
                    y + 14.0,
                    FontWeight::Regular,
                    19.0,
                    TextAlign::Right,
                    rgba(pal.text, text_a),
                );
            } else if foc {
                self.text.push_text(
                    "Options ›",
                    750.0,
                    y + 14.0,
                    FontWeight::Regular,
                    19.0,
                    TextAlign::Right,
                    rgba(RGB_SKY_BRIGHT, 0.90 * text_a),
                );
            }

            if ev.enabled {
                push_maint_life_bar(
                    &mut self.ribbons,
                    ev,
                    &MaintLifeBarSpec {
                        x0: 368.0,
                        x1: 750.0,
                        y: y + 32.0,
                        focused: foc,
                        time_s: f.time_s,
                        reset_wave: if foc { f.vehicle.maint_reset_wave } else { 0.0 },
                    },
                    vis,
                    day_boost,
                );
            }

            // Unified Settings-style single delicate luminous focus beam beneath the focused row.
            if foc {
                let beam_rgb = match ev.health {
                    MaintenanceHealth::Overdue | MaintenanceHealth::DueSoon => pal.main,
                    _ => [0.94, 0.97, 1.0],
                };
                self.ribbons.push_tapered_h_beam(BeamSpec {
                    center: (559.0, if ev.enabled { y + 42.0 } else { y + 36.0 }),
                    span_radius: 104.0,
                    taper_power: 1.35,
                    half_w: 4.2,
                    falloff_rate: 1.25,
                    color: rgba(beam_rgb, (0.64 * vis * day_boost).min(1.0)),
                    steps: 20,
                });
            }
        }

        self.draw_maint_warnings_row(f, focus_idx, in_actions, style);
    }

    fn draw_maint_warnings_row(
        &mut self,
        f: &KodoFrameState,
        focus_idx: usize,
        in_actions: bool,
        style: VehicleStyle,
    ) {
        let wy = vehicle_maint_row_y(VEHICLE_MAINT_WARNINGS_ROW);
        let w_foc = in_actions && focus_idx == VEHICLE_MAINT_WARNINGS_ROW;
        let warn_pal = f.warnings.highest_severity.map(warning_severity_palette);

        if let Some((pal_rgb, pal_warm)) = warn_pal {
            self.draw_maint_warnings_active(f, wy, w_foc, (pal_rgb, pal_warm), style);
        } else {
            self.draw_maint_warnings_clear(f, wy, w_foc, style);
        }
    }

    fn draw_maint_warnings_active(
        &mut self,
        f: &KodoFrameState,
        wy: f32,
        w_foc: bool,
        palette: ([f32; 3], [f32; 3]),
        style: VehicleStyle,
    ) {
        let (pal_rgb, pal_warm) = palette;
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let row_dim = day_mix(0.84, 0.92, f.day_w);
        let warn_count = f.warnings.count();
        let mut big_buf = StackStr::<24>::new();
        let mut sub_buf = StackStr::<48>::new();

        let (spine_half_h, spine_w) = if w_foc { (24.0, 3.0) } else { (18.0, 2.4) };
        self.ribbons.push_rounded_rect_fill(
            356.0,
            wy - spine_half_h,
            356.0 + spine_w,
            wy + spine_half_h,
            1.5,
            rgba(pal_rgb, vis),
        );
        push_telltale_icon(
            &mut self.ribbons,
            WarningIconKind::WarningTriangle,
            377.0,
            wy - 12.0,
            18.0,
            2.0,
            rgba(pal_rgb, vis),
        );
        self.text.push_text(
            "Warnings",
            396.0,
            wy - 12.0,
            if w_foc {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            },
            if w_foc { FONT_CTA } else { FONT_BODY_LG },
            TextAlign::Left,
            if w_foc {
                rgba(RGB_WHITE, text_a)
            } else {
                rgba(RGB_TEXT_ROW, row_dim * text_a)
            },
        );

        let _ = write!(big_buf, "{warn_count} Active");
        self.text.push_text(
            big_buf.as_str(),
            750.0,
            wy - 12.0,
            FontWeight::Medium,
            if w_foc { FONT_CTA } else { FONT_BODY_LG },
            TextAlign::Right,
            rgba(pal_warm, text_a),
        );

        let max_sub_w = if w_foc { 308.0 } else { 378.0 };
        if let Some(top_id) = f.warnings.top_warning() {
            let top_title = top_id.spec().title;
            if warn_count > 1 {
                let _ = write!(sub_buf, "{top_title} · +{} more", warn_count - 1);
                if self
                    .text
                    .measure_width(sub_buf.as_str(), FontWeight::Regular, 19.0)
                    > max_sub_w
                {
                    let mut suffix = StackStr::<20>::new();
                    let _ = write!(suffix, "… · +{} more", warn_count - 1);
                    let suf_w = self
                        .text
                        .measure_width(suffix.as_str(), FontWeight::Regular, 19.0);
                    let title_budget = (max_sub_w - suf_w).max(40.0);
                    let mut end_byte = 0usize;
                    for (b_idx, ch) in top_title.char_indices() {
                        let next_end = b_idx + ch.len_utf8();
                        if self.text.measure_width(
                            &top_title[..next_end],
                            FontWeight::Regular,
                            19.0,
                        ) <= title_budget
                        {
                            end_byte = next_end;
                        } else {
                            break;
                        }
                    }
                    let trimmed = top_title[..end_byte].trim_end();
                    sub_buf.clear();
                    let _ = write!(sub_buf, "{trimmed}{}", suffix.as_str());
                }
            } else {
                let _ = write!(sub_buf, "{top_title}");
            }
        }
        self.text.push_truncated(
            sub_buf.as_str(),
            max_sub_w,
            [368.0, wy + 15.0],
            FontWeight::Regular,
            19.0,
            TextAlign::Left,
            rgba(pal_warm, (if w_foc { 0.90 } else { 0.72 }) * text_a),
        );

        if w_foc {
            self.text.push_text(
                "View ›",
                750.0,
                wy + 15.0,
                FontWeight::Regular,
                19.0,
                TextAlign::Right,
                rgba(RGB_SKY_BRIGHT, 0.90 * text_a),
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (559.0, wy + 36.0),
                span_radius: 104.0,
                taper_power: 1.35,
                half_w: 4.2,
                falloff_rate: 1.25,
                color: rgba(pal_rgb, (0.66 * vis * day_boost).min(1.0)),
                steps: 20,
            });
        }
    }

    fn draw_maint_warnings_clear(
        &mut self,
        f: &KodoFrameState,
        wy: f32,
        w_foc: bool,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let row_dim = day_mix(0.84, 0.92, f.day_w);

        self.text.push_text(
            "Warnings",
            368.0,
            wy - 12.0,
            if w_foc {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            },
            if w_foc { FONT_CTA } else { FONT_BODY_LG },
            TextAlign::Left,
            if w_foc {
                rgba(RGB_WHITE, text_a)
            } else {
                rgba(RGB_TEXT_ROW, row_dim * text_a)
            },
        );

        self.text.push_text(
            "Clear",
            750.0,
            wy - 12.0,
            if w_foc {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            },
            if w_foc { FONT_CTA } else { FONT_BODY_LG },
            TextAlign::Right,
            if w_foc {
                rgba(RGB_SLATE_TEXT, text_a)
            } else {
                rgba(RGB_SLATE_LIGHT, 0.76 * text_a)
            },
        );

        self.text.push_truncated(
            "No active vehicle warnings",
            if w_foc { 294.0 } else { 378.0 },
            [368.0, wy + 15.0],
            FontWeight::Regular,
            19.0,
            TextAlign::Left,
            if w_foc {
                rgba(RGB_SLATE_LIGHT, 0.86 * text_a)
            } else {
                rgba(RGB_SLATE_DIM, 0.82 * text_a)
            },
        );

        if w_foc {
            self.text.push_text(
                "View ›",
                750.0,
                wy + 15.0,
                FontWeight::Regular,
                19.0,
                TextAlign::Right,
                rgba(RGB_SKY_BRIGHT, 0.90 * text_a),
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (559.0, wy + 36.0),
                span_radius: 104.0,
                taper_power: 1.35,
                half_w: 4.2,
                falloff_rate: 1.25,
                color: [0.94, 0.97, 1.0, (0.64 * vis * day_boost).min(1.0)],
                steps: 20,
            });
        }
    }
}
