//! Settings valley row renderers (toggles, inline-silk sliders, cycles, info rows).

use core::fmt::Write;

use super::{SettingsPaneContext, settings_row_alphas};
use crate::layout::{SettingsListLayout, slider_track_bounds};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::InlineSliderStyle;
use crate::renderer::{KodoRenderer, day_mix};
use crate::state::{
    KodoEngine, KodoFrameState, SettingKind, SettingRowId, SettingsZone, SliderFormat,
    format_slider_value, settings_row_screen_y_with_layout,
};
use crate::tokens::{
    ALPHA_NEIGHBOR_DIM, ALPHA_SECONDARY_MIN, FONT_BODY, FONT_BODY_LG, FONT_CAPTION, FONT_CTA,
    FONT_SUBHEAD, RADIUS_SLIDER_KNOB, RADIUS_TOGGLE_KNOB, RGB_ICE_CYAN, RGB_MINT_BRIGHT,
    RGB_SILVER_COOL, RGB_TEXT_BODY, RGB_TEXT_ROW, RGB_WHITE, ROW_MARGIN_LEFT_X, ROW_VALUE_RIGHT_X,
    STROKE_SLIDER_FILL, STROKE_SLIDER_TRACK, STROKE_STANDARD, STROKE_TOGGLE_TRACK, rgba,
};

#[derive(Clone, Copy)]
pub(super) struct RowDrawStyle {
    pub(super) y: f32,
    pub(super) row_alpha: f32,
    pub(super) is_foc: bool,
    pub(super) is_adj: bool,
    pub(super) is_exp: bool,
}

#[derive(Clone, Copy)]
struct SliderParams {
    val: i32,
    min: i32,
    max: i32,
    unit: &'static str,
    format: SliderFormat,
}

impl KodoRenderer {
    pub(super) fn draw_settings_rows(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
        layout: SettingsListLayout,
    ) {
        let rows = engine.active_settings_rows();
        let vis_min_y = layout.feather_top0 - 18.0;
        let vis_max_y = layout.feather_bot_end + 18.0;
        let expanded_idx = if ctx.active_group.is_some() {
            None
        } else {
            f.expanded_phone_idx
        };

        for (i, row) in rows.iter().enumerate() {
            let y = settings_row_screen_y_with_layout(
                rows,
                i,
                expanded_idx,
                ctx.exp_e,
                f.set_scroll_y,
                layout,
            );
            if !(vis_min_y..=vis_max_y).contains(&y) {
                continue;
            }
            let is_exp = expanded_idx.is_some()
                && matches!(row.id, SettingRowId::CarPlayPairedDevice(di) if Some(di) == expanded_idx);
            let is_foc = !ctx.in_rail && i == f.set_row_idx;
            let is_adj = f.set_zone == SettingsZone::Adjust && i == f.set_row_idx;
            let disabled_badge = engine.setting_row_disabled_badge(row.id);
            let (mut row_alpha, mut label_alpha) = settings_row_alphas(
                f.set_zone,
                is_foc || is_exp,
                disabled_badge.is_some(),
                ctx.adj_w,
                ctx.browse_alpha,
                f.day_w,
            );
            if ctx.has_exp && !is_exp {
                let neighbor_dim = 1.0 + (ALPHA_NEIGHBOR_DIM - 1.0) * ctx.exp_e;
                row_alpha *= neighbor_dim;
                label_alpha *= neighbor_dim;
            }

            let is_pair_new = row.id == SettingRowId::CarPlayPairNew;
            let (lw, lsz, lcol) = if is_pair_new {
                (
                    if is_foc {
                        FontWeight::Medium
                    } else {
                        FontWeight::Regular
                    },
                    if is_foc { FONT_CTA } else { FONT_BODY_LG },
                    rgba(RGB_ICE_CYAN, row_alpha),
                )
            } else if is_foc || is_adj || is_exp {
                (FontWeight::Medium, FONT_CTA, rgba(RGB_WHITE, label_alpha))
            } else {
                (
                    FontWeight::Regular,
                    FONT_BODY_LG,
                    rgba(RGB_TEXT_ROW, label_alpha),
                )
            };
            self.text.push_truncated(
                row.label_str(),
                410.0,
                [ROW_MARGIN_LEFT_X, y],
                lw,
                lsz,
                TextAlign::Left,
                lcol,
            );

            let style = RowDrawStyle {
                y,
                row_alpha,
                is_foc,
                is_adj,
                is_exp,
            };
            match row.kind {
                SettingKind::Toggle { on } => {
                    self.draw_setting_toggle(f, style, disabled_badge, on);
                }
                SettingKind::Slider {
                    val,
                    min,
                    max,
                    unit,
                    format,
                    ..
                } => {
                    let params = SliderParams {
                        val,
                        min,
                        max,
                        unit,
                        format,
                    };
                    self.draw_setting_slider(f, ctx, style, disabled_badge, params);
                }
                SettingKind::Cycle { options, idx } => {
                    self.draw_setting_cycle(f, style, disabled_badge, options, idx);
                }
                SettingKind::Action { hint, .. } => {
                    self.draw_setting_action(
                        engine,
                        f,
                        ctx,
                        row,
                        style,
                        disabled_badge,
                        hint.as_str(),
                    );
                }
                SettingKind::Info { val } => {
                    self.text.push_truncated(
                        val.as_str(),
                        320.0,
                        [ROW_VALUE_RIGHT_X, y],
                        FontWeight::Regular,
                        FONT_CAPTION,
                        TextAlign::Right,
                        [
                            0.835,
                            0.875,
                            0.922,
                            day_mix(0.82, 0.94, f.day_w) * row_alpha,
                        ],
                    );
                }
            }
        }
    }

    fn draw_setting_toggle(
        &mut self,
        f: &KodoFrameState,
        style: RowDrawStyle,
        disabled_badge: Option<&str>,
        on: bool,
    ) {
        if let Some(badge) = disabled_badge {
            self.text.push_text(
                badge,
                ROW_VALUE_RIGHT_X,
                style.y,
                FontWeight::Regular,
                FONT_CAPTION,
                TextAlign::Right,
                [0.82, 0.88, 0.94, style.row_alpha],
            );
            return;
        }
        self.draw_kodo_toggle_control(style.y, 682.0, 732.0, on, style.row_alpha, f.day_w);
    }

    /// Shared Kodo Obsidian toggle pill + On/Off label used identically across Settings and
    /// Maintenance inline editor rows (`track_x0..track_x1` defines the 50 px horizontal rail).
    pub(in crate::renderer) fn draw_kodo_toggle_control(
        &mut self,
        y: f32,
        track_x0: f32,
        track_x1: f32,
        on: bool,
        row_alpha: f32,
        day_w: f32,
    ) {
        let tcol = if on {
            rgba(RGB_WHITE, row_alpha)
        } else {
            rgba(RGB_SILVER_COOL, day_mix(0.76, 0.88, day_w) * row_alpha)
        };
        self.text.push_text(
            if on { "On" } else { "Off" },
            track_x0 - 22.0,
            y,
            FontWeight::Medium,
            FONT_CAPTION,
            TextAlign::Right,
            tcol,
        );
        let track_a = if on {
            day_mix(ALPHA_SECONDARY_MIN, 0.78, day_w)
        } else {
            day_mix(0.28, 0.42, day_w)
        } * row_alpha;
        self.ribbons.push_segment(
            (track_x0, y),
            (track_x1, y),
            STROKE_TOGGLE_TRACK,
            rgba(RGB_WHITE, track_a),
            true,
        );
        let knob_col = if on {
            rgba(RGB_WHITE, row_alpha)
        } else {
            rgba(RGB_SILVER_COOL, day_mix(0.74, 0.88, day_w) * row_alpha)
        };
        self.ribbons.push_disc(
            if on { track_x1 - 2.0 } else { track_x0 + 2.0 },
            y,
            RADIUS_TOGGLE_KNOB,
            knob_col,
        );
    }

    /// Shared Kodo Obsidian rest-state slider track + luminous fill + knob used identically across
    /// Settings and Maintenance inline editor rows.
    pub(in crate::renderer) fn draw_kodo_rest_slider_bar(
        &mut self,
        y: f32,
        bounds: (f32, f32),
        norm: f32,
        zero_norm: Option<f32>,
        alpha: f32,
        day_w: f32,
    ) {
        let (x0, x1) = bounds;
        let fx = x0 + norm.clamp(0.0, 1.0) * (x1 - x0);
        self.ribbons.push_segment(
            (x0, y),
            (x1, y),
            STROKE_SLIDER_TRACK,
            rgba(RGB_WHITE, day_mix(0.18, 0.32, day_w) * alpha),
            true,
        );
        if let Some(zn) = zero_norm {
            let zx = x0 + zn.clamp(0.0, 1.0) * (x1 - x0);
            if (fx - zx).abs() > 1.5 {
                let (fa, fb) = if fx < zx { (fx, zx) } else { (zx, fx) };
                self.ribbons.push_segment(
                    (fa, y),
                    (fb, y),
                    STROKE_SLIDER_FILL,
                    rgba(RGB_WHITE, alpha),
                    true,
                );
            }
        } else if (fx - x0).abs() > 1.5 {
            self.ribbons.push_segment(
                (x0, y),
                (fx, y),
                STROKE_SLIDER_FILL,
                rgba(RGB_WHITE, alpha),
                true,
            );
        }
        self.ribbons
            .push_disc(fx, y, RADIUS_SLIDER_KNOB, rgba(RGB_WHITE, alpha));
    }

    fn draw_setting_slider(
        &mut self,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
        style: RowDrawStyle,
        disabled_badge: Option<&str>,
        params: SliderParams,
    ) {
        if let Some(badge) = disabled_badge {
            self.text.push_text(
                badge,
                ROW_VALUE_RIGHT_X,
                style.y,
                FontWeight::Regular,
                FONT_CAPTION,
                TextAlign::Right,
                [0.82, 0.88, 0.94, style.row_alpha],
            );
            return;
        }
        let s_expand = if style.is_foc { ctx.inline_s } else { 0.0 };
        let norm = if style.is_foc && s_expand > 0.02 {
            f.slider_norm.clamp(0.0, 1.0)
        } else {
            ((params.val - params.min) as f32 / (params.max - params.min).max(1) as f32)
                .clamp(0.0, 1.0)
        };
        let (x0, x1) = slider_track_bounds(s_expand);
        let is_bipolar = params.min < 0 && params.max > 0;
        let zx = if is_bipolar {
            x0 + ((0 - params.min) as f32 / (params.max - params.min) as f32) * (x1 - x0)
        } else {
            x0
        };

        if is_bipolar {
            let half_h = 5.0 + 2.0 * s_expand;
            self.ribbons.push_segment(
                (zx, style.y - half_h),
                (zx, style.y + half_h),
                STROKE_STANDARD,
                rgba(RGB_WHITE, (0.28 + 0.14 * s_expand) * style.row_alpha),
                false,
            );
        }

        let rest_a = (1.0 - s_expand * 1.15).max(0.0) * style.row_alpha;
        let zero_norm = is_bipolar
            .then(|| ((0 - params.min) as f32 / (params.max - params.min) as f32).clamp(0.0, 1.0));
        if rest_a > 0.02 {
            self.draw_kodo_rest_slider_bar(style.y, (x0, x1), norm, zero_norm, rest_a, f.day_w);
        }

        if s_expand > 0.01 {
            self.ribbons.push_inline_silk_slider(InlineSliderStyle {
                row_y: style.y,
                takeover_w: s_expand,
                slider_norm: norm,
                zero_norm,
                t_sec: f.time_s,
                vis: ctx.set_vis,
                day_boost: ctx.day_boost,
            });
        }

        let val_label = format_slider_value(params.val, params.unit, params.format);
        let val_px = (FONT_BODY + 6.0 * s_expand).round();
        let val_col = if s_expand > 0.25 {
            rgba(RGB_MINT_BRIGHT, style.row_alpha)
        } else {
            rgba(RGB_WHITE, style.row_alpha)
        };
        self.text.push_text(
            val_label.as_str(),
            ROW_VALUE_RIGHT_X,
            style.y,
            FontWeight::Medium,
            val_px,
            TextAlign::Right,
            val_col,
        );
    }

    fn draw_setting_cycle(
        &mut self,
        f: &KodoFrameState,
        style: RowDrawStyle,
        disabled_badge: Option<&str>,
        options: &[&str],
        idx: usize,
    ) {
        if let Some(badge) = disabled_badge {
            self.text.push_text(
                badge,
                ROW_VALUE_RIGHT_X,
                style.y,
                FontWeight::Regular,
                FONT_CAPTION,
                TextAlign::Right,
                [0.82, 0.88, 0.94, style.row_alpha],
            );
            return;
        }
        let opt = options.get(idx).copied().unwrap_or("");
        self.str_buf.clear();
        let _ = if style.is_adj {
            write!(self.str_buf, "‹  {opt}  ›")
        } else {
            write!(self.str_buf, "{opt}  ›")
        };
        let (cw, csz, ccol) = if style.is_adj {
            (
                FontWeight::Medium,
                FONT_SUBHEAD,
                rgba(RGB_MINT_BRIGHT, style.row_alpha),
            )
        } else {
            (
                FontWeight::Regular,
                FONT_BODY,
                rgba(
                    RGB_TEXT_BODY,
                    day_mix(0.86, 0.96, f.day_w) * style.row_alpha,
                ),
            )
        };
        self.text.push_text(
            self.str_buf.as_str(),
            ROW_VALUE_RIGHT_X,
            style.y,
            cw,
            csz,
            TextAlign::Right,
            ccol,
        );
    }
}
