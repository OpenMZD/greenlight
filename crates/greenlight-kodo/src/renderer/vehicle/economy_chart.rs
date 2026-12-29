//! Vehicle Tab 2 lower stage: 15-minute telemetry skyline spline and recent-drives pillars.

use core::fmt::Write;

use super::economy::EconomyMetrics;
use super::{
    RGB_EMERALD, RGB_EMERALD_BRIGHT, RGB_MINT_SOFT, RGB_SILVER_COOL, RGB_SKY_BRIGHT, RGB_SKY_CYAN,
    RGB_SLATE_TEXT, VehicleStyle, eval_quad,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::BeamSpec;
use crate::state::{
    EconomyChartView, KodoEngine, KodoFrameState, SKYLINE_BUCKET_COUNT, VehicleZone,
};
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

const GX0: f32 = 58.0;
const GX1: f32 = 744.0;
const GY_TOP: f32 = 286.0;
const GY_BOT: f32 = 424.0;

impl KodoRenderer {
    pub(super) fn draw_economy_stage_header(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let in_actions = f.vehicle.zone == VehicleZone::Actions;
        let toggle_focused = in_actions && f.vehicle.action_idx == 0;
        let reset_focused = in_actions && f.vehicle.action_idx == 1;
        let reset_blocked = engine.maintenance_action_disabled_badge().is_some();

        let (stage_title, toggle_lbl) = match f.vehicle.eco_chart_view {
            EconomyChartView::Skyline15Min => ("15-Min History", "Recent Drives  ›"),
            EconomyChartView::RecentDrives => ("Recent Drives", "15-Min History  ›"),
        };
        self.text.push_text(
            stage_title,
            GX0,
            262.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.80 * text_a),
        );

        self.draw_economy_reset_action(reset_focused, reset_blocked, style);

        self.text.push_text(
            toggle_lbl,
            GX1,
            262.0,
            if toggle_focused {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            },
            20.0,
            TextAlign::Right,
            rgba(
                if toggle_focused {
                    RGB_WHITE
                } else {
                    RGB_SKY_BRIGHT
                },
                text_a,
            ),
        );
        if toggle_focused {
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (GX1 - 74.0, 278.0),
                span_radius: 68.0,
                taper_power: 1.3,
                half_w: 3.4,
                falloff_rate: 1.2,
                color: rgba(RGB_SKY_BRIGHT, (0.85 * vis * day_boost).min(1.0)),
                steps: 16,
            });
        }
    }

    /// Lower-stage header when Engine is Off with saved `Recent Drives` history (omits empty 15-Min toggle).
    pub(super) fn draw_economy_saved_only_header(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        style: VehicleStyle,
    ) {
        let in_actions = f.vehicle.zone == VehicleZone::Actions;
        let reset_focused = in_actions && f.vehicle.action_idx == 1;
        let reset_blocked = engine.maintenance_action_disabled_badge().is_some();

        self.text.push_text(
            "Recent Drives",
            GX0,
            262.0,
            FontWeight::Regular,
            20.0,
            TextAlign::Left,
            rgba(RGB_SLATE_TEXT, 0.80 * style.text_a),
        );
        self.draw_economy_reset_action(reset_focused, reset_blocked, style);
    }

    fn draw_economy_reset_action(
        &mut self,
        reset_focused: bool,
        reset_blocked: bool,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        let reset_col = if reset_focused {
            if reset_blocked {
                rgba(RGB_SLATE_TEXT, 0.82 * text_a)
            } else {
                rgba(RGB_WHITE, text_a)
            }
        } else if reset_blocked {
            rgba(RGB_SLATE_LIGHT, 0.64 * text_a)
        } else {
            rgba(RGB_SLATE_TEXT, 0.72 * text_a)
        };
        // Always centered at x=522 to match `HIT_VEHICLE_ECO_RESET` (`468..572`).
        self.text.push_text(
            "Reset",
            522.0,
            262.0,
            if reset_focused {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            },
            20.0,
            TextAlign::Center,
            reset_col,
        );
        if reset_focused {
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (522.0, 278.0),
                span_radius: 34.0,
                taper_power: 1.3,
                half_w: 3.0,
                falloff_rate: 1.2,
                color: rgba(RGB_WHITE, (0.72 * vis * day_boost).min(1.0)),
                steps: 14,
            });
        }
    }

    pub(super) fn draw_economy_skyline(
        &mut self,
        f: &KodoFrameState,
        m: &EconomyMetrics,
        style: VehicleStyle,
    ) {
        let tel = &f.vehicle.tel;
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;

        // Dashed Drive Average reference line
        if let Some(avg) = m.avg_opt {
            let norm = (avg / m.max_val).clamp(0.0, 1.0);
            let avg_y = GY_BOT - norm * (GY_BOT - GY_TOP);
            let mut dx = GX0;
            while dx < GX1 {
                let x_end = (dx + 5.0).min(GX1);
                self.ribbons.push_segment(
                    (dx, avg_y),
                    (x_end, avg_y),
                    1.2,
                    [1.0, 1.0, 1.0, 0.22 * vis],
                    false,
                );
                dx += 11.0;
            }
        }

        // Collect valid skyline points into a fixed stack buffer (zero alloc)
        let mut pts = [(0.0f32, 0.0f32, false); SKYLINE_BUCKET_COUNT + 1];
        let mut n_pts = 0usize;
        for &b in tel
            .skyline
            .buckets
            .iter()
            .take(tel.skyline.len.min(SKYLINE_BUCKET_COUNT))
        {
            if b.valid
                && let Some(val) = m.unit.from_l_per_100km(b.l_per_100km)
            {
                let disp = tel
                    .eco_smooth
                    .skyline_val_for(m.unit, n_pts)
                    .unwrap_or(val)
                    .clamp(0.0, m.max_val);
                pts[n_pts] = (0.0, disp, b.had_ieloop_harvest);
                n_pts += 1;
            }
        }
        if n_pts < SKYLINE_BUCKET_COUNT
            && let Some(live_b) = tel.skyline.live_bucket()
            && let Some(val) = m.unit.from_l_per_100km(live_b.l_per_100km)
        {
            let disp = tel
                .eco_smooth
                .skyline_live_for(m.unit)
                .unwrap_or(val)
                .clamp(0.0, m.max_val);
            pts[n_pts] = (0.0, disp, live_b.had_ieloop_harvest);
            n_pts += 1;
        }

        if n_pts >= 2 {
            self.draw_economy_skyline_curve(
                &mut pts[..n_pts],
                m.max_val,
                f.vehicle.ieloop_equipped,
                vis,
                day_boost,
            );
            // Clean time axis labels (`y = 450`) strictly when history curve has >= 2 points.
            self.text.push_text(
                "-15m",
                GX0,
                450.0,
                FontWeight::Regular,
                20.0,
                TextAlign::Left,
                rgba(RGB_SLATE_LIGHT, 0.76 * text_a),
            );
            if f.vehicle.ieloop_equipped {
                let leg = "i-ELOOP harvest crests";
                let leg_w = self.text.measure_width(leg, FontWeight::Regular, 20.0);
                let dot_x = 400.0 - (leg_w * 0.5) - 10.0;
                self.ribbons
                    .push_disc(dot_x, 450.0, 3.8, rgba(RGB_SKY_BRIGHT, 0.85 * vis));
                self.text.push_text(
                    leg,
                    dot_x + 10.0,
                    450.0,
                    FontWeight::Regular,
                    20.0,
                    TextAlign::Left,
                    rgba(RGB_SKY_BRIGHT, 0.78 * text_a),
                );
            }
            self.text.push_text(
                "Now",
                GX1,
                450.0,
                FontWeight::Regular,
                20.0,
                TextAlign::Right,
                rgba(RGB_SLATE_LIGHT, 0.76 * text_a),
            );
        } else {
            // Calm static early-drive state before 2 minutes of driving (zero ellipsis, no empty axes).
            self.ribbons.push_segment(
                (GX0, GY_BOT),
                (GX1, GY_BOT),
                1.4,
                [1.0, 1.0, 1.0, 0.16 * vis],
                true,
            );
            self.text.push_text(
                "History builds after 2 min of driving",
                400.0,
                (GY_TOP + GY_BOT) * 0.5,
                FontWeight::Regular,
                20.0,
                TextAlign::Center,
                rgba(RGB_SLATE_LIGHT, 0.74 * text_a),
            );
        }
    }

    fn draw_economy_skyline_curve(
        &mut self,
        pts: &mut [(f32, f32, bool)],
        max_val: f32,
        has_ie: bool,
        vis: f32,
        day_boost: f32,
    ) {
        let n_pts = pts.len();
        let denom = (n_pts - 1) as f32;
        for (i, p) in pts.iter_mut().enumerate() {
            let x = GX0 + (i as f32 / denom) * (GX1 - GX0);
            let y = GY_BOT - (p.1 / max_val).clamp(0.0, 1.0) * (GY_BOT - GY_TOP);
            p.0 = x;
            p.1 = y;
        }
        let fill_rgb = if has_ie { RGB_SKY_CYAN } else { RGB_EMERALD };
        let fill_top_a = if has_ie { 0.24 } else { 0.22 } * vis;
        let curve_core_col = rgba(
            if has_ie {
                RGB_SKY_BRIGHT
            } else {
                RGB_EMERALD_BRIGHT
            },
            (vis * day_boost).min(1.0),
        );

        // Build evaluated smooth quadratic-midpoint spline into fixed stack buffer
        let mut spline = [(0.0f32, 0.0f32); 80];
        let mut s_len = 0usize;
        let push_sp = |arr: &mut [(f32, f32); 80], len: &mut usize, pt: (f32, f32)| {
            if *len < arr.len() {
                arr[*len] = pt;
                *len += 1;
            }
        };
        push_sp(&mut spline, &mut s_len, (pts[0].0, pts[0].1));
        let mut cur_start = (pts[0].0, pts[0].1);
        for j in 1..n_pts {
            let prev = (pts[j - 1].0, pts[j - 1].1);
            let cur = (pts[j].0, pts[j].1);
            let mid = ((prev.0 + cur.0) * 0.5, (prev.1 + cur.1) * 0.5);
            for st in 1..=4 {
                let t = st as f32 / 4.0;
                let q = eval_quad(cur_start.0, cur_start.1, prev.0, prev.1, mid.0, mid.1, t);
                push_sp(&mut spline, &mut s_len, q);
            }
            cur_start = mid;
        }
        push_sp(
            &mut spline,
            &mut s_len,
            (pts[n_pts - 1].0, pts[n_pts - 1].1),
        );

        // Translucent vertical gradient fill beneath evaluated spline
        for k in 0..s_len.saturating_sub(1) {
            let (x0, y0) = spline[k];
            let (x1, y1) = spline[k + 1];
            let h0 = ((GY_BOT - y0) / (GY_BOT - GY_TOP)).clamp(0.0, 1.0);
            let h1 = ((GY_BOT - y1) / (GY_BOT - GY_TOP)).clamp(0.0, 1.0);
            let top_a = fill_top_a * (0.45 + 0.55 * ((h0 + h1) * 0.5));
            self.ribbons.push_trapezoid_grad(
                (x0, y0),
                (x1, y1),
                (x0, GY_BOT),
                (x1, GY_BOT),
                rgba(fill_rgb, top_a),
                [fill_rgb[0], fill_rgb[1], fill_rgb[2], 0.0],
            );
        }

        // Clean single-pass silk crest curve (trimmed for GC2000 60 fps fillrate)
        self.ribbons
            .begin_path(spline[0].0, spline[0].1, curve_core_col);
        for &(sx, sy) in &spline[1..s_len] {
            self.ribbons.path_line_to(sx, sy, curve_core_col);
        }
        self.ribbons.stroke_path(2.6, false, true);

        // Cyan i-ELOOP harvest crest jewels seated on evaluated spline + white Now beacon
        for m in 0..n_pts {
            let is_last = m == n_pts - 1;
            let show_harvest = has_ie && pts[m].2;
            if show_harvest || is_last {
                let jy = if !is_last && m > 0 {
                    0.125 * pts[m - 1].1 + 0.75 * pts[m].1 + 0.125 * pts[m + 1].1
                } else {
                    pts[m].1
                };
                if is_last {
                    self.ribbons
                        .push_disc(pts[m].0, jy, 5.2, rgba(RGB_WHITE, vis));
                } else {
                    self.ribbons
                        .push_disc(pts[m].0, jy, 3.8, rgba(RGB_SKY_BRIGHT, vis));
                }
            }
        }
    }

    pub(super) fn draw_economy_recent_drives(
        &mut self,
        f: &KodoFrameState,
        m: &EconomyMetrics,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let prior = f.vehicle.tel.recent_drives.as_slice();
        let prior_show = prior.len().min(5);
        let prior_start = prior.len().saturating_sub(prior_show);
        let mut vals = [0.0f32; 6];
        let mut labels = [""; 6];
        let mut count = 0usize;
        let default_labels = ["-5d", "-4d", "-3d", "-2d", "Prev"];
        for i in 0..prior_show {
            let e = prior[prior_start + i];
            if let Some(v) = m.unit.from_l_per_100km(e.l_per_100km) {
                vals[count] = f
                    .vehicle
                    .tel
                    .eco_smooth
                    .recent_val_for(m.unit, count)
                    .unwrap_or(v);
                let lbl_idx = 5 - prior_show + i;
                labels[count] = default_labels[lbl_idx.min(4)];
                count += 1;
            }
        }
        if let Some(now_v) = m.this_drive_opt {
            vals[count] = now_v;
            labels[count] = "This Drive";
            count += 1;
        }

        if count == 0 {
            self.ribbons.push_segment(
                (GX0, GY_BOT),
                (GX1, GY_BOT),
                1.4,
                [1.0, 1.0, 1.0, 0.16 * vis],
                true,
            );
            self.text.push_text(
                "Drive averages appear once underway",
                400.0,
                (GY_TOP + GY_BOT) * 0.5,
                FontWeight::Regular,
                20.0,
                TextAlign::Center,
                rgba(RGB_SLATE_LIGHT, 0.72 * text_a),
            );
            return;
        }

        let data_max = vals[..count].iter().copied().fold(0.0f32, f32::max);
        let pillar_max = (data_max * 1.12)
            .clamp(m.max_val * 0.45, m.max_val)
            .max(1.0);
        let bar_span = (GY_BOT - GY_TOP - 16.0).max(40.0);
        let step = (GX1 - GX0) / (count as f32);
        for ti in 0..count {
            let cx = GX0 + step * (ti as f32 + 0.5);
            let is_now = labels[ti] == "This Drive";
            let v = vals[ti];
            let ph = ((v.min(pillar_max)) / pillar_max) * bar_span;
            let y_top = GY_BOT - ph.max(8.0);
            let col = if is_now { RGB_EMERALD } else { RGB_SKY_BRIGHT };
            self.ribbons.push_segment_grad(
                (cx, GY_BOT),
                (cx, y_top),
                if is_now { 10.0 } else { 7.0 },
                rgba(col, 0.06 * vis),
                rgba(col, (if is_now { 0.95 } else { 0.72 }) * vis),
            );
            self.ribbons.push_disc(
                cx,
                y_top,
                if is_now { 4.8 } else { 3.4 },
                rgba(RGB_WHITE, vis),
            );
            self.str_buf.clear();
            let _ = write!(self.str_buf, "{v:.1}");
            self.text.push_text(
                self.str_buf.as_str(),
                cx,
                y_top - 16.0,
                if is_now {
                    FontWeight::Semibold
                } else {
                    FontWeight::Medium
                },
                if is_now { 22.0 } else { 20.0 },
                TextAlign::Center,
                if is_now {
                    rgba(RGB_MINT_SOFT, text_a)
                } else {
                    rgba(RGB_SILVER_COOL, text_a)
                },
            );
            self.text.push_text(
                labels[ti],
                cx,
                450.0,
                FontWeight::Regular,
                20.0,
                TextAlign::Center,
                rgba(RGB_SLATE_LIGHT, 0.78 * text_a),
            );
        }
    }
}
