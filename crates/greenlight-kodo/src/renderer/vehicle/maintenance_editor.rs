//! Vehicle Tab 3 inline drill-down schedule editor on the right half of the Maintenance screen.

use core::fmt::Write;

use super::chassis_art::{MaintLifeBarSpec, push_maint_life_bar};
use super::maintenance::format_maint_eval;
use super::{
    RGB_AMBER_WARM, RGB_MINT_SOFT, RGB_SKY_BRIGHT, VehicleStyle, maint_palette, write_commas,
};
use crate::layout::{VEHICLE_MAINT_SLIDER_X0, VEHICLE_MAINT_SLIDER_X1, vehicle_maint_edit_row_y};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::{BeamSpec, StackStr};
use crate::state::{
    KM_PER_MILE, KodoEngine, KodoFrameState, KodoMaintenanceSchedules, MaintenanceEditRowKind,
    MaintenanceHealth, MaintenanceServiceEval, MaintenanceServiceId,
};
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

struct EditRowCtx<'a> {
    focus_eval: &'a MaintenanceServiceEval,
    disabled_badge: Option<&'static str>,
    ry: f32,
    rfoc: bool,
    row_a: f32,
}

impl KodoRenderer {
    pub(super) fn draw_maint_inline_editor(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        focus_eval: &MaintenanceServiceEval,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let tel = &f.vehicle_tel;
        let svc = focus_eval.id;
        let pal = maint_palette(focus_eval.health);

        let mut big_buf = StackStr::<24>::new();
        let mut sub_buf = StackStr::<48>::new();
        let mut status_tag = "";
        format_maint_eval(
            focus_eval,
            f.vehicle_imperial,
            &mut big_buf,
            &mut sub_buf,
            &mut status_tag,
        );

        self.text.push_text(
            svc.title(),
            368.0,
            142.0,
            FontWeight::Semibold,
            28.0,
            TextAlign::Left,
            rgba(RGB_WHITE, text_a),
        );
        self.text.push_text(
            big_buf.as_str(),
            750.0,
            142.0,
            FontWeight::Semibold,
            28.0,
            TextAlign::Right,
            rgba(pal.main, text_a),
        );

        push_maint_life_bar(
            &mut self.ribbons,
            focus_eval,
            &MaintLifeBarSpec {
                x0: 368.0,
                x1: 750.0,
                y: 174.0,
                focused: true,
                time_s: f.time_s,
                reset_wave: f.vehicle_maint_reset_wave,
            },
            vis,
            day_boost,
        );

        let (rows, row_count) = tel.maint_schedules.edit_rows(svc);
        let edit_idx = f.vehicle_maint_edit_row.min(row_count.saturating_sub(1));
        let disabled_badge = engine.maintenance_action_disabled_badge();

        for (er, &kind) in rows.iter().enumerate().take(row_count) {
            let ry = vehicle_maint_edit_row_y(er, row_count);
            let rfoc = er == edit_idx;
            let half_h = if row_count >= 5 { 22.0 } else { 26.0 };
            let park_gated = matches!(
                kind,
                MaintenanceEditRowKind::ResetAction | MaintenanceEditRowKind::CycleOilMode
            ) && disabled_badge.is_some();

            if rfoc {
                let bg_a = (if park_gated { 0.035 } else { 0.07 }) * vis * day_boost;
                self.ribbons.push_gradient_rect(
                    358.0,
                    ry - half_h,
                    762.0,
                    ry,
                    [1.0, 1.0, 1.0, 0.0],
                    [1.0, 1.0, 1.0, bg_a],
                );
                self.ribbons.push_gradient_rect(
                    358.0,
                    ry,
                    762.0,
                    ry + half_h,
                    [1.0, 1.0, 1.0, bg_a],
                    [1.0, 1.0, 1.0, 0.0],
                );
                self.ribbons.push_tapered_h_beam(BeamSpec {
                    center: (560.0, ry + half_h - 1.0),
                    span_radius: 104.0,
                    taper_power: 1.4,
                    half_w: 3.6,
                    falloff_rate: 1.2,
                    color: [
                        235.0 / 255.0,
                        244.0 / 255.0,
                        1.0,
                        ((if park_gated { 0.34 } else { 0.65 }) * vis * day_boost).min(1.0),
                    ],
                    steps: 20,
                });
            }

            let row_a = (if park_gated { 0.64 } else { 1.0 }) * text_a;
            let lbl = maint_edit_row_label(kind, svc, tel.maint_schedules.oil_flexible);
            self.text.push_text(
                lbl,
                368.0,
                ry,
                if rfoc {
                    FontWeight::Medium
                } else {
                    FontWeight::Regular
                },
                if rfoc { 23.0 } else { 21.0 },
                TextAlign::Left,
                if rfoc {
                    rgba(RGB_WHITE, row_a)
                } else {
                    [232.0 / 255.0, 240.0 / 255.0, 248.0 / 255.0, 0.80 * row_a]
                },
            );

            let row_ctx = EditRowCtx {
                focus_eval,
                disabled_badge,
                ry,
                rfoc,
                row_a,
            };
            self.draw_maint_edit_row_value(f, kind, &row_ctx, vis);
        }
    }

    fn draw_maint_edit_row_value(
        &mut self,
        f: &KodoFrameState,
        kind: MaintenanceEditRowKind,
        ctx: &EditRowCtx<'_>,
        vis: f32,
    ) {
        let tel = &f.vehicle_tel;
        let svc = ctx.focus_eval.id;
        let slot = tel.maint_schedules.slot(svc);
        let ry = ctx.ry;
        let row_a = ctx.row_a;

        match kind {
            MaintenanceEditRowKind::ToggleEnabled => {
                self.draw_maint_toggle_value(slot.enabled, ry, row_a, vis);
            }
            MaintenanceEditRowKind::CycleOilMode => {
                if let Some(badge) = ctx.disabled_badge {
                    let short = if badge == "Ignition Required" {
                        "IG-ON"
                    } else {
                        "Park Required"
                    };
                    self.text.push_text(
                        short,
                        750.0,
                        ry,
                        FontWeight::Regular,
                        19.0,
                        TextAlign::Right,
                        [204.0 / 255.0, 219.0 / 255.0, 235.0 / 255.0, row_a],
                    );
                } else {
                    let mode_txt = if tel.maint_schedules.oil_flexible {
                        "Flexible  ›"
                    } else {
                        "Fixed  ›"
                    };
                    self.text.push_text(
                        mode_txt,
                        750.0,
                        ry,
                        FontWeight::Medium,
                        21.0,
                        TextAlign::Right,
                        rgba(RGB_SKY_BRIGHT, row_a),
                    );
                }
            }
            MaintenanceEditRowKind::DistanceSlider => {
                self.draw_maint_distance_slider_value(f, svc, slot.interval_km, ctx, vis);
            }
            MaintenanceEditRowKind::TimeSlider => {
                self.draw_maint_time_slider_value(f, slot.interval_months, ctx, vis);
            }
            MaintenanceEditRowKind::ResetAction => {
                if let Some(badge) = ctx.disabled_badge {
                    let short = if badge == "Ignition Required" {
                        "IG-ON Required"
                    } else {
                        "Park Required"
                    };
                    self.text.push_text(
                        short,
                        750.0,
                        ry,
                        FontWeight::Regular,
                        19.0,
                        TextAlign::Right,
                        [204.0 / 255.0, 219.0 / 255.0, 235.0 / 255.0, row_a],
                    );
                } else {
                    let chev_col = if ctx.focus_eval.health == MaintenanceHealth::Overdue {
                        rgba(RGB_AMBER_WARM, row_a)
                    } else {
                        rgba(RGB_MINT_SOFT, row_a)
                    };
                    self.text.push_text(
                        "›",
                        750.0,
                        ry,
                        FontWeight::Medium,
                        22.0,
                        TextAlign::Right,
                        chev_col,
                    );
                }
            }
        }
    }

    fn draw_maint_toggle_value(&mut self, on: bool, ry: f32, row_a: f32, vis: f32) {
        self.text.push_text(
            if on { "On" } else { "Off" },
            684.0,
            ry,
            FontWeight::Medium,
            20.0,
            TextAlign::Right,
            if on {
                rgba(RGB_WHITE, row_a)
            } else {
                [195.0 / 255.0, 208.0 / 255.0, 223.0 / 255.0, 0.72 * row_a]
            },
        );
        self.ribbons.push_segment(
            (700.0, ry),
            (748.0, ry),
            3.0,
            [1.0, 1.0, 1.0, (if on { 0.62 } else { 0.24 }) * vis],
            true,
        );
        self.ribbons.push_disc(
            if on { 746.0 } else { 702.0 },
            ry,
            6.8,
            if on {
                rgba(RGB_WHITE, vis)
            } else {
                rgba(RGB_SLATE_LIGHT, vis)
            },
        );
    }

    fn draw_maint_distance_slider_value(
        &mut self,
        f: &KodoFrameState,
        svc: MaintenanceServiceId,
        interval_km: u32,
        ctx: &EditRowCtx<'_>,
        vis: f32,
    ) {
        let (min_u, max_u, step_u) =
            KodoMaintenanceSchedules::distance_slider_bounds(svc, f.vehicle_imperial);
        let cur_disp = if f.vehicle_imperial {
            ((interval_km as f32 / KM_PER_MILE) / step_u as f32).round() as u32 * step_u
        } else {
            ((interval_km as f32) / step_u as f32).round() as u32 * step_u
        }
        .clamp(min_u, max_u);
        let norm = ((cur_disp - min_u) as f32) / ((max_u - min_u).max(1) as f32);
        self.draw_maint_slider_track(ctx.ry, norm, ctx.rfoc && f.vehicle_maint_adjusting, vis);
        self.str_buf.clear();
        write_commas(&mut self.str_buf, cur_disp);
        let _ = write!(
            self.str_buf,
            " {}",
            if f.vehicle_imperial { "mi" } else { "km" }
        );
        self.text.push_text(
            self.str_buf.as_str(),
            750.0,
            ctx.ry,
            FontWeight::Medium,
            20.0,
            TextAlign::Right,
            rgba(RGB_WHITE, ctx.row_a),
        );
    }

    fn draw_maint_time_slider_value(
        &mut self,
        f: &KodoFrameState,
        interval_months: u8,
        ctx: &EditRowCtx<'_>,
        vis: f32,
    ) {
        let (min_m, max_m, _) = KodoMaintenanceSchedules::time_slider_bounds();
        let cur_m = interval_months.clamp(min_m, max_m);
        let norm = f32::from(cur_m - min_m) / f32::from((max_m - min_m).max(1));
        self.draw_maint_slider_track(ctx.ry, norm, ctx.rfoc && f.vehicle_maint_adjusting, vis);
        self.str_buf.clear();
        let _ = write!(self.str_buf, "{cur_m} mo");
        self.text.push_text(
            self.str_buf.as_str(),
            750.0,
            ctx.ry,
            FontWeight::Medium,
            20.0,
            TextAlign::Right,
            rgba(RGB_WHITE, ctx.row_a),
        );
    }

    fn draw_maint_slider_track(&mut self, ry: f32, norm: f32, adjusting: bool, vis: f32) {
        let sfx =
            VEHICLE_MAINT_SLIDER_X0 + norm * (VEHICLE_MAINT_SLIDER_X1 - VEHICLE_MAINT_SLIDER_X0);
        self.ribbons.push_segment(
            (VEHICLE_MAINT_SLIDER_X0, ry),
            (VEHICLE_MAINT_SLIDER_X1, ry),
            3.0,
            [1.0, 1.0, 1.0, 0.22 * vis],
            true,
        );
        self.ribbons.push_segment(
            (VEHICLE_MAINT_SLIDER_X0, ry),
            (sfx, ry),
            3.2,
            if adjusting {
                rgba(RGB_SKY_BRIGHT, vis)
            } else {
                rgba(RGB_WHITE, vis)
            },
            true,
        );
        self.ribbons.push_disc(
            sfx,
            ry,
            if adjusting { 6.2 } else { 4.8 },
            rgba(RGB_WHITE, vis),
        );
    }
}

fn maint_edit_row_label(
    kind: MaintenanceEditRowKind,
    svc: MaintenanceServiceId,
    oil_flexible: bool,
) -> &'static str {
    match kind {
        MaintenanceEditRowKind::ToggleEnabled => "Reminder",
        MaintenanceEditRowKind::CycleOilMode => "Mode",
        MaintenanceEditRowKind::DistanceSlider => "Distance",
        MaintenanceEditRowKind::TimeSlider => "Time",
        MaintenanceEditRowKind::ResetAction => match svc {
            MaintenanceServiceId::Oil if oil_flexible => "Reset Oil Life",
            MaintenanceServiceId::Oil => "Reset Oil Change",
            MaintenanceServiceId::Tires => "Reset Rotation",
            MaintenanceServiceId::Scheduled => "Reset Scheduled",
        },
    }
}
