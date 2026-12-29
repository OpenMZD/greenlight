//! Vehicle Tab 3 inline drill-down schedule editor unified onto Kodo Settings zero-box components.

use core::fmt::Write;

use super::chassis_art::{MaintLifeBarSpec, push_maint_life_bar};
use super::maintenance::format_maint_eval;
use super::{RGB_AMBER_WARM, RGB_MINT_SOFT, VehicleStyle, maint_palette, write_commas};
use crate::layout::{VEHICLE_MAINT_SLIDER_X0, VEHICLE_MAINT_SLIDER_X1, vehicle_maint_edit_row_y};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{BeamSpec, InlineSliderStyle, StackStr};
use crate::renderer::{KodoRenderer, day_mix};
use crate::state::{
    KM_PER_MILE, KodoEngine, KodoFrameState, KodoMaintenanceSchedules, MaintenanceEditRowKind,
    MaintenanceHealth, MaintenanceServiceEval, MaintenanceServiceId,
};
use crate::tokens::{
    FONT_BODY, FONT_BODY_LG, FONT_CAPTION, FONT_CTA, RGB_MINT_BRIGHT, RGB_TEXT_BODY, RGB_TEXT_ROW,
    RGB_WHITE, rgba,
};

struct EditRowCtx<'a> {
    focus_eval: &'a MaintenanceServiceEval,
    disabled_badge: Option<&'static str>,
    ry: f32,
    rfoc: bool,
    row_a: f32,
    style: VehicleStyle,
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
        let row_dim = day_mix(0.84, 0.92, f.day_w);
        let tel = &f.vehicle.tel;
        let svc = focus_eval.id;
        let pal = maint_palette(focus_eval.health);

        let mut big_buf = StackStr::<24>::new();
        let mut sub_buf = StackStr::<48>::new();
        let mut status_tag = "";
        format_maint_eval(
            focus_eval,
            f.vehicle.imperial,
            &mut big_buf,
            &mut sub_buf,
            &mut status_tag,
        );

        self.text.push_text(
            svc.title(),
            368.0,
            142.0,
            FontWeight::Medium,
            26.0,
            TextAlign::Left,
            rgba(RGB_WHITE, text_a),
        );
        self.text.push_text(
            big_buf.as_str(),
            750.0,
            142.0,
            FontWeight::Medium,
            26.0,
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
                reset_wave: f.vehicle.maint_reset_wave,
            },
            vis,
            day_boost,
        );

        let (rows, row_count) = tel.maint_schedules.edit_rows(svc);
        let edit_idx = f.vehicle.maint_edit_row.min(row_count.saturating_sub(1));
        let disabled_badge = engine.maintenance_action_disabled_badge();
        let half_h = if row_count >= 5 { 24.0 } else { 28.0 };
        let hair_a = 0.055 * vis * day_boost;

        for (er, &kind) in rows.iter().enumerate().take(row_count) {
            let ry = vehicle_maint_edit_row_y(er, row_count);
            let rfoc = er == edit_idx;
            let is_adj = rfoc && f.vehicle.maint_adjusting;
            let park_gated = matches!(
                kind,
                MaintenanceEditRowKind::ResetAction | MaintenanceEditRowKind::CycleOilMode
            ) && disabled_badge.is_some();

            // Subtle Settings-style horizon hairlines between editor rows (strictly right of x=344).
            if er + 1 < row_count {
                self.ribbons.push_tapered_h_beam(BeamSpec {
                    center: (559.0, ry + half_h),
                    span_radius: 104.0,
                    taper_power: 1.55,
                    half_w: 2.4,
                    falloff_rate: 1.45,
                    color: [0.88, 0.93, 1.0, hair_a],
                    steps: 16,
                });
            }

            if rfoc {
                let beam_rgb = if is_adj {
                    [0.68, 0.94, 0.82]
                } else {
                    [0.94, 0.97, 1.0]
                };
                let beam_a = if park_gated {
                    0.34
                } else if is_adj {
                    0.82
                } else {
                    0.62
                };
                self.ribbons.push_tapered_h_beam(BeamSpec {
                    center: (559.0, ry + half_h - 1.0),
                    span_radius: 104.0,
                    taper_power: 1.35,
                    half_w: 4.2,
                    falloff_rate: 1.25,
                    color: rgba(beam_rgb, (beam_a * vis * day_boost).min(1.0)),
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
                if rfoc {
                    if row_count >= 5 { 23.0 } else { FONT_CTA }
                } else if row_count >= 5 {
                    21.0
                } else {
                    FONT_BODY_LG
                },
                TextAlign::Left,
                if rfoc {
                    rgba(RGB_WHITE, row_a)
                } else {
                    rgba(RGB_TEXT_ROW, row_dim * row_a)
                },
            );

            let row_ctx = EditRowCtx {
                focus_eval,
                disabled_badge,
                ry,
                rfoc,
                row_a,
                style,
            };
            self.draw_maint_edit_row_value(f, kind, &row_ctx);
        }
    }

    fn draw_maint_edit_row_value(
        &mut self,
        f: &KodoFrameState,
        kind: MaintenanceEditRowKind,
        ctx: &EditRowCtx<'_>,
    ) {
        let tel = &f.vehicle.tel;
        let svc = ctx.focus_eval.id;
        let slot = tel.maint_schedules.slot(svc);
        let ry = ctx.ry;
        let row_a = ctx.row_a;

        match kind {
            MaintenanceEditRowKind::ToggleEnabled => {
                self.draw_kodo_toggle_control(ry, 700.0, 750.0, slot.enabled, row_a, f.day_w);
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
                        FONT_CAPTION,
                        TextAlign::Right,
                        [0.82, 0.88, 0.94, row_a],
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
                        if ctx.rfoc {
                            FontWeight::Medium
                        } else {
                            FontWeight::Regular
                        },
                        FONT_BODY,
                        TextAlign::Right,
                        if ctx.rfoc {
                            rgba(RGB_WHITE, row_a)
                        } else {
                            rgba(RGB_TEXT_BODY, day_mix(0.86, 0.96, f.day_w) * row_a)
                        },
                    );
                }
            }
            MaintenanceEditRowKind::DistanceSlider => {
                self.draw_maint_distance_slider_value(f, svc, slot.interval_km, ctx);
            }
            MaintenanceEditRowKind::TimeSlider => {
                self.draw_maint_time_slider_value(f, slot.interval_months, ctx);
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
                        FONT_CAPTION,
                        TextAlign::Right,
                        [0.82, 0.88, 0.94, row_a],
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
                        FONT_BODY_LG,
                        TextAlign::Right,
                        chev_col,
                    );
                }
            }
        }
    }

    fn draw_maint_distance_slider_value(
        &mut self,
        f: &KodoFrameState,
        svc: MaintenanceServiceId,
        interval_km: u32,
        ctx: &EditRowCtx<'_>,
    ) {
        let (min_u, max_u, step_u) =
            KodoMaintenanceSchedules::distance_slider_bounds(svc, f.vehicle.imperial);
        let cur_disp = if f.vehicle.imperial {
            ((interval_km as f32 / KM_PER_MILE) / step_u as f32).round() as u32 * step_u
        } else {
            ((interval_km as f32) / step_u as f32).round() as u32 * step_u
        }
        .clamp(min_u, max_u);
        let norm = ((cur_disp - min_u) as f32) / ((max_u - min_u).max(1) as f32);
        let adjusting = ctx.rfoc && f.vehicle.maint_adjusting;
        self.draw_maint_unified_slider(f, ctx, norm, adjusting);
        self.str_buf.clear();
        write_commas(&mut self.str_buf, cur_disp);
        let _ = write!(
            self.str_buf,
            " {}",
            if f.vehicle.imperial { "mi" } else { "km" }
        );
        self.text.push_text(
            self.str_buf.as_str(),
            750.0,
            ctx.ry,
            FontWeight::Medium,
            FONT_BODY,
            TextAlign::Right,
            rgba(
                if adjusting {
                    RGB_MINT_BRIGHT
                } else {
                    RGB_WHITE
                },
                ctx.row_a,
            ),
        );
    }

    fn draw_maint_time_slider_value(
        &mut self,
        f: &KodoFrameState,
        interval_months: u8,
        ctx: &EditRowCtx<'_>,
    ) {
        let (min_m, max_m, _) = KodoMaintenanceSchedules::time_slider_bounds();
        let cur_m = interval_months.clamp(min_m, max_m);
        let norm = f32::from(cur_m - min_m) / f32::from((max_m - min_m).max(1));
        let adjusting = ctx.rfoc && f.vehicle.maint_adjusting;
        self.draw_maint_unified_slider(f, ctx, norm, adjusting);
        self.str_buf.clear();
        let _ = write!(self.str_buf, "{cur_m} mo");
        self.text.push_text(
            self.str_buf.as_str(),
            750.0,
            ctx.ry,
            FontWeight::Medium,
            FONT_BODY,
            TextAlign::Right,
            rgba(
                if adjusting {
                    RGB_MINT_BRIGHT
                } else {
                    RGB_WHITE
                },
                ctx.row_a,
            ),
        );
    }

    fn draw_maint_unified_slider(
        &mut self,
        f: &KodoFrameState,
        ctx: &EditRowCtx<'_>,
        norm: f32,
        adjusting: bool,
    ) {
        let bounds = (VEHICLE_MAINT_SLIDER_X0, VEHICLE_MAINT_SLIDER_X1);
        if adjusting {
            self.ribbons.push_inline_silk_slider_in_span(
                InlineSliderStyle {
                    row_y: ctx.ry,
                    takeover_w: 1.0,
                    slider_norm: norm,
                    zero_norm: None,
                    t_sec: f.time_s,
                    vis: ctx.style.vis,
                    day_boost: ctx.style.day_boost,
                },
                bounds,
            );
        } else {
            self.draw_kodo_rest_slider_bar(ctx.ry, bounds, norm, None, ctx.row_a, f.day_w);
        }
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
