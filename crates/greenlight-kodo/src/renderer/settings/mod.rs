//! PASS 6: Settings category ridge and scrollable row plane (Z=2).

mod actions;
pub(in crate::renderer) mod dev_qr;
pub(in crate::renderer) mod qr_art;
mod rows;

use super::{KodoRenderer, day_mix};
use crate::layout::SettingsListLayout;
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{BeamSpec, smoothstep};
use crate::state::{
    KodoEngine, KodoFrameState, NavRoute, SettingRowId, SettingsZone, ease_out_cubic_01,
    settings_cat_x, settings_cat_y, settings_row_screen_y_with_layout,
};
use crate::tokens::{
    ALPHA_NEIGHBOR_DIM, ALPHA_SECONDARY_MIN, RGB_FILAMENT_ICE, SCREEN_CENTER_X, SCROLL_TRACK_X,
    STROKE_HAIRLINE, STROKE_SCROLL_THUMB, rgba,
};

/// Real 7-inch Mazda backlit TN-LVDS floor for safety-inhibited Settings rows.
/// Avoids double-dimming by `valley_dim` / `row_dim` so `"Park Required"` rows stay
/// unmistakably dimmed vs `1.0` active rows while remaining 100% legible under ambient glare.
#[inline]
pub(super) fn inhibited_row_alpha(day_w: f32) -> f32 {
    day_mix(ALPHA_SECONDARY_MIN, 0.72, day_w)
}

/// Computes `(row_alpha, label_alpha)` for a Settings row, ensuring safety-inhibited rows
/// are never double-dimmed by `valley_dim` (when browsing top tabs) or `row_dim` (unfocused pane).
#[inline]
pub(super) fn settings_row_alphas(
    zone: SettingsZone,
    is_foc: bool,
    is_inhibited: bool,
    adj_w: f32,
    browse_alpha: f32,
    day_w: f32,
) -> (f32, f32) {
    let in_rail = zone == SettingsZone::Rail;
    let valley_dim = day_mix(0.80, 0.90, day_w);
    let row_dim = day_mix(0.84, 0.92, day_w);
    if is_inhibited {
        let adj_fade = if is_foc { 1.0 } else { 1.0 - 0.72 * adj_w };
        let a = inhibited_row_alpha(day_w) * adj_fade * browse_alpha;
        (a, a)
    } else {
        let row_alpha = if in_rail {
            valley_dim
        } else if is_foc {
            1.0
        } else {
            1.0 - 0.72 * adj_w
        } * browse_alpha;
        let label_alpha = if is_foc || in_rail {
            row_alpha
        } else {
            row_dim * row_alpha
        };
        (row_alpha, label_alpha)
    }
}

/// Shared computed frame state for rendering Plane 6b (Settings valley chrome + rows).
pub(super) struct SettingsPaneContext {
    pub(super) browse_alpha: f32,
    pub(super) ridge_browse_alpha: f32,
    pub(super) adj_w: f32,
    pub(super) inline_s: f32,
    pub(super) set_vis: f32,
    pub(super) ridge_set_vis: f32,
    pub(super) day_boost: f32,
    pub(super) exp_e: f32,
    pub(super) in_subpage: bool,
    pub(super) in_rail: bool,
    pub(super) expanded_phone_idx: Option<usize>,
    pub(super) has_exp: bool,
}

impl KodoRenderer {
    pub(super) fn draw_settings_planes(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        set_vis: f32,
        ui_vis: f32,
        day_boost: f32,
    ) {
        let cats = engine.settings_cats();
        if cats.is_empty() {
            return;
        }
        let ridge_browse_alpha = ui_vis * smoothstep(0.50, 0.90, f.screen_w[1]);
        let pane_alpha_mul = f.settings_sub_pane_alpha();
        let browse_alpha = ridge_browse_alpha * pane_alpha_mul;
        let pane_set_vis = set_vis * pane_alpha_mul;
        let adj_w = f.adjust_w.clamp(0.0, 1.0);
        let inline_s = f.takeover_w.clamp(0.0, 1.0);
        let in_subpage = matches!(
            f.nav_route,
            NavRoute::SettingsGroup(_)
                | NavRoute::SettingsWifi
                | NavRoute::SettingsCarPlayWifi
                | NavRoute::SettingsDeveloper
                | NavRoute::SettingsDevWifiQr
        );
        let in_rail = !in_subpage && f.set_zone == SettingsZone::Rail;
        let exp_e = ease_out_cubic_01(f.phone_expand_s.clamp(0.0, 1.0));
        let expanded_phone_idx = if !in_subpage || f.nav_route == NavRoute::SettingsCarPlayWifi {
            f.expanded_phone_idx
        } else {
            None
        };
        let has_exp = expanded_phone_idx.is_some() && exp_e > 0.02;

        let ctx = SettingsPaneContext {
            browse_alpha,
            ridge_browse_alpha,
            adj_w,
            inline_s,
            set_vis: pane_set_vis,
            ridge_set_vis: set_vis,
            day_boost,
            exp_e,
            in_subpage,
            in_rail,
            expanded_phone_idx,
            has_exp,
        };

        // Plane 6a: Settings Horizon Ridge (y=126) + Category Headers
        self.draw_settings_ridge(engine, f, &ctx);

        // Plane 6b: Ephemeral iPhone QR Home Wi-Fi Setup screen
        if f.nav_route == NavRoute::SettingsDevWifiQr {
            self.draw_settings_dev_qr(engine, f, &ctx);
            return;
        }

        if ctx.browse_alpha <= 0.015 && ctx.set_vis <= 0.015 {
            return;
        }

        // Plane 6b: Settings Valley Rows (standard tab, Vehicle groups, or drilled-in sub-page)
        let pane_mvp = f.pose_set_pane.to_mvp_800x480();
        let layout = engine.settings_list_layout();

        self.ribbons.clear();
        self.text.clear();

        self.draw_settings_pane_chrome(engine, f, &ctx, layout);
        self.draw_settings_rows(engine, f, &ctx, layout);

        let feather = Some(layout.feather());
        self.flush_ribbons_with_feather(&pane_mvp, feather);
        self.flush_text_with_feather(&pane_mvp, feather);

        if matches!(
            f.nav_route,
            NavRoute::SettingsWifi | NavRoute::SettingsDeveloper
        ) {
            self.draw_dev_footer_whisper(engine, f, &ctx);
        }
    }

    fn draw_settings_ridge(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
    ) {
        let ridge_sub_fade = 1.0 - smoothstep(0.0, 0.34, f.subpage_w.clamp(0.0, 1.0));
        let ridge_alpha = ridge_sub_fade * ctx.ridge_browse_alpha * (1.0 - 0.36 * ctx.adj_w);
        if ridge_alpha <= 0.015 {
            return;
        }
        let ridge_mvp = f.pose_set_rail.to_mvp_800x480();
        self.ribbons.clear();
        self.text.clear();

        self.ribbons.push_settings_ridge(
            f.cat_x,
            f.rail_act,
            f.col_a,
            ctx.ridge_set_vis * ridge_sub_fade * (1.0 - 0.35 * ctx.adj_w),
            ctx.day_boost,
        );

        let dim_in = day_mix(0.76, 0.88, f.day_w);
        let dim_out = day_mix(0.64, 0.78, f.day_w);
        let cats = engine.settings_cats();
        let cat_count = cats.len();
        for (i, cat) in cats.iter().enumerate() {
            let cx = settings_cat_x(i, cat_count);
            let cy = settings_cat_y(cx);
            let is_sel = i == f.set_cat_idx;
            let is_foc = ctx.in_rail && is_sel;
            let (w, sz, col) = if is_foc {
                (FontWeight::Medium, 29.0, [1.0, 1.0, 1.0, ridge_alpha])
            } else if is_sel {
                (
                    FontWeight::Medium,
                    25.0,
                    [1.0, 1.0, 1.0, day_mix(0.90, 0.98, f.day_w) * ridge_alpha],
                )
            } else {
                (
                    FontWeight::Regular,
                    23.0,
                    [
                        0.863,
                        0.902,
                        0.941,
                        (if ctx.in_rail { dim_in } else { dim_out }) * ridge_alpha,
                    ],
                )
            };
            self.text
                .push_text(cat.name, cx, cy, w, sz, TextAlign::Center, col);
        }

        self.flush_ribbons(&ridge_mvp, false);
        self.flush_text(&ridge_mvp, false);
    }

    fn draw_settings_pane_chrome(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
        layout: SettingsListLayout,
    ) {
        let rows = engine.active_settings_rows();
        let pane_active = if ctx.in_subpage {
            1.0
        } else {
            1.0 - f.rail_act
        };
        let vis_min_y = layout.feather_top0 - 18.0;
        let vis_max_y = layout.feather_bot_end + 18.0;

        // 1. Scrolling horizon depth hairlines between rows
        let hair_a = (0.042 + (0.090 - 0.042) * f.rail_act)
            * (1.0 - 0.55 * ctx.adj_w)
            * ctx.set_vis
            * ctx.day_boost;
        let expanded_idx = ctx.expanded_phone_idx;
        for i in 0..rows.len().saturating_sub(1) {
            let is_exp = expanded_idx.is_some()
                && matches!(rows[i].id, SettingRowId::CarPlayPairedDevice(di) if Some(di) == expanded_idx);
            if is_exp && ctx.has_exp {
                continue;
            }
            let y_row = settings_row_screen_y_with_layout(
                rows,
                i,
                expanded_idx,
                ctx.exp_e,
                f.set_scroll_y,
                layout,
            );
            let y_sep = y_row + layout.row_pitch * 0.5;
            if (layout.feather_top0..=layout.feather_bot_end).contains(&y_sep) {
                let dim_mul = if ctx.has_exp {
                    1.0 - (1.0 - ALPHA_NEIGHBOR_DIM) * ctx.exp_e
                } else {
                    1.0
                };
                self.ribbons.push_tapered_h_beam(BeamSpec {
                    center: (400.0, y_sep),
                    span_radius: 326.0,
                    taper_power: 1.55,
                    half_w: 3.2,
                    falloff_rate: 1.45,
                    color: [0.88, 0.93, 1.0, hair_a * dim_mul],
                    steps: 16,
                });
            }
        }

        // 2. Full-width active row focus beam + soft aura
        if pane_active > 0.01 && !ctx.has_exp && (vis_min_y..=vis_max_y).contains(&f.row_screen_y) {
            let focus_dim = if rows
                .get(f.set_row_idx)
                .and_then(|r| engine.setting_row_disabled_badge(r.id))
                .is_some()
            {
                inhibited_row_alpha(f.day_w)
            } else {
                1.0
            };
            let beam_col = [
                0.94 + (0.68 - 0.94) * ctx.adj_w,
                0.97 + (0.94 - 0.97) * ctx.adj_w,
                1.00 + (0.82 - 1.00) * ctx.adj_w,
            ];
            let glow_col = [
                (f.col_a[0] + 0.22).min(1.0) * (1.0 - ctx.adj_w) + 0.45 * ctx.adj_w,
                (f.col_a[1] + 0.22).min(1.0) * (1.0 - ctx.adj_w) + 0.82 * ctx.adj_w,
                (f.col_a[2] + 0.22).min(1.0) * (1.0 - ctx.adj_w) + 0.64 * ctx.adj_w,
            ];
            self.ribbons.push_gaussian_aura(
                400.0,
                f.row_screen_y,
                188.0,
                19.0,
                [
                    glow_col[0],
                    glow_col[1],
                    glow_col[2],
                    0.14 * pane_active * ctx.set_vis * ctx.day_boost * focus_dim,
                ],
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (SCREEN_CENTER_X, f.row_screen_y + layout.focus_beam_dy),
                span_radius: 332.0,
                taper_power: 1.35,
                half_w: 4.8,
                falloff_rate: 1.25,
                color: [
                    beam_col[0],
                    beam_col[1],
                    beam_col[2],
                    (0.54 + 0.34 * ctx.adj_w)
                        * pane_active
                        * ctx.set_vis
                        * ctx.day_boost
                        * focus_dim,
                ],
                steps: 24,
            });
        }

        // 3. Right-edge whisper-fine scroll filament (`x=774`)
        if f.scroll_vis > 0.01 {
            let ridge_damp = 0.16 + 0.84 * pane_active;
            let sv = f.scroll_vis * ridge_damp * ctx.set_vis * ctx.day_boost;
            self.ribbons.push_segment(
                (SCROLL_TRACK_X, layout.scroll_track_top),
                (SCROLL_TRACK_X, layout.scroll_track_bot),
                STROKE_HAIRLINE,
                rgba(RGB_FILAMENT_ICE, 0.06 * sv),
                true,
            );
            let t0 = f.set_scroll_meta[2];
            let t1 = f.set_scroll_meta[3];
            self.ribbons.push_segment(
                (SCROLL_TRACK_X, t0),
                (SCROLL_TRACK_X, t1),
                STROKE_SCROLL_THUMB,
                rgba(RGB_FILAMENT_ICE, 0.72 * sv),
                true,
            );
        }
    }
}
