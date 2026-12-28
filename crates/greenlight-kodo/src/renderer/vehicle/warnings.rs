//! Full-width Vehicle `Warnings List` and `Warning Detail` sub-pages.

use core::fmt::Write;
use std::f32::consts::TAU;

use super::{RGB_EMERALD_BRIGHT, RGB_SILVER_COOL, RGB_SKY_BRIGHT, RGB_SLATE_DIM, VehicleStyle};
use crate::layout::vehicle_warnings_list_metrics;
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::{ArcGeom, BeamSpec};
use crate::renderer::telltales::{
    push_horizontal_wash, push_telltale_icon, warning_severity_palette,
};
use crate::state::{KodoFrameState, WarningId};
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

struct WarningRowLayout {
    cy: f32,
    row_pitch: f32,
    title_dy: f32,
    action_dy: f32,
    compact: bool,
    focused: bool,
    draw_separator: bool,
}

impl KodoRenderer {
    /// Serene empty-state body shared by `Warnings List` (0 active) and fallback `Warning Detail`.
    fn draw_empty_warnings_body(&mut self, style: VehicleStyle) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        self.ribbons.push_radial_glow(
            400.0,
            222.0,
            130.0,
            0.025,
            rgba(RGB_EMERALD_BRIGHT, (0.10 * vis * day_boost).min(1.0)),
        );
        self.ribbons.push_arc_stroke(
            ArcGeom {
                center: (400.0, 214.0),
                radius: 26.0,
                start_ang: 0.0,
                end_ang: TAU,
            },
            2.0,
            rgba(RGB_EMERALD_BRIGHT, 0.65 * vis),
            32,
            false,
        );
        let check_col = rgba(RGB_EMERALD_BRIGHT, vis);
        self.ribbons.begin_path(390.0, 215.0, check_col);
        self.ribbons.path_line_to(397.0, 222.0, check_col);
        self.ribbons.path_line_to(411.0, 206.0, check_col);
        self.ribbons.stroke_path(2.6, false, true);

        self.text.push_text(
            "No active warnings",
            400.0,
            284.0,
            FontWeight::Semibold,
            28.0,
            TextAlign::Center,
            [248.0 / 255.0, 250.0 / 255.0, 252.0 / 255.0, text_a],
        );
        self.text.push_text(
            "All monitored systems normal",
            400.0,
            324.0,
            FontWeight::Regular,
            22.0,
            TextAlign::Center,
            rgba(RGB_SLATE_LIGHT, 0.82 * text_a),
        );
    }

    /// Full-width `Warnings List` (`NavRoute::VehicleWarningsList`).
    ///
    /// Uses full `800×480` below the unified top bar (zero car diagram, zero speed lockout),
    /// adaptive row density (`3` spacious rows at `148 / 98` when `<= 3`; `4` windowed rows at
    /// `118 / 82` + right scroll filament when `>= 4`), and zero heap allocations.
    pub(super) fn draw_vehicle_warnings_list(&mut self, f: &KodoFrameState, style: VehicleStyle) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (400.0, 66.0),
            span_radius: 368.0,
            taper_power: 1.0,
            half_w: 1.2,
            falloff_rate: 1.0,
            color: [1.0, 1.0, 1.0, 0.12 * vis],
            steps: 24,
        });

        let count = f.warnings.count();
        if count == 0 {
            self.draw_empty_warnings_body(style);
            return;
        }

        let ids = f.warnings.as_slice();
        let (row_top, row_pitch, vis_rows) = vehicle_warnings_list_metrics(count);
        let max_scroll = count.saturating_sub(vis_rows);
        let scroll_top = f.warnings.list_scroll_top.min(max_scroll);
        let sel_idx = f.warnings.list_idx.min(count - 1);
        let visible_end = (scroll_top + vis_rows).min(count);

        // Focused row atmospheric halo, melted horizontal wash, and left severity spine
        if sel_idx >= scroll_top && sel_idx < visible_end {
            let slot = sel_idx - scroll_top;
            let sel_cy = row_top + (slot as f32) * row_pitch;
            let (foc_rgb, _) = warning_severity_palette(ids[sel_idx].spec().severity);
            let wash_half_h = (row_pitch * 0.39).min(38.0);
            let spine_half_h = (row_pitch * 0.29).min(28.0);

            self.ribbons.push_radial_glow(
                210.0,
                sel_cy,
                220.0,
                0.024,
                rgba(foc_rgb, (0.085 * vis * day_boost).min(1.0)),
            );
            push_horizontal_wash(
                &mut self.ribbons,
                42.0,
                sel_cy - wash_half_h,
                748.0,
                sel_cy + wash_half_h,
                rgba(foc_rgb, (0.13 * vis * day_boost).min(1.0)),
                [foc_rgb[0], foc_rgb[1], foc_rgb[2], 0.0],
            );
            self.ribbons.push_radial_glow(
                52.0,
                sel_cy,
                22.0,
                0.055,
                rgba(foc_rgb, (0.24 * vis * day_boost).min(1.0)),
            );
            self.ribbons.push_rounded_rect_fill(
                40.0,
                sel_cy - spine_half_h,
                43.5,
                sel_cy + spine_half_h,
                1.8,
                rgba(foc_rgb, vis),
            );
        }

        let compact = count >= 4;
        let title_dy = if compact { -11.0 } else { -13.0 };
        let action_dy = if compact { 14.0 } else { 16.0 };

        for (slot, &id) in ids[scroll_top..visible_end].iter().enumerate() {
            let idx = scroll_top + slot;
            let row = WarningRowLayout {
                cy: row_top + (slot as f32) * row_pitch,
                row_pitch,
                title_dy,
                action_dy,
                compact,
                focused: idx == sel_idx,
                draw_separator: slot + 1 < visible_end - scroll_top,
            };
            self.draw_warning_list_row(id, &row, vis, text_a);
        }

        // Subtle right-edge scroll filament when > 4 warnings are active
        if count > vis_rows {
            self.draw_warning_list_scrollbar(count, vis_rows, scroll_top, max_scroll, vis);
        }

        // Bottom quiet guidance hint (zero speed lockout)
        self.str_buf.clear();
        if count > vis_rows {
            let _ = write!(
                self.str_buf,
                "{} of {}  ·  Rotate or swipe to scroll",
                sel_idx + 1,
                count
            );
        } else {
            let _ = write!(self.str_buf, "Push OK or tap any warning for full guidance");
        }
        self.text.push_text(
            self.str_buf.as_str(),
            400.0,
            442.0,
            FontWeight::Regular,
            18.0,
            TextAlign::Center,
            rgba(RGB_SLATE_DIM, 0.86 * text_a),
        );
    }

    fn draw_warning_list_row(
        &mut self,
        id: WarningId,
        row: &WarningRowLayout,
        vis: f32,
        text_a: f32,
    ) {
        let cy = row.cy;
        let foc = row.focused;
        let compact = row.compact;
        let spec = id.spec();
        let (pal_rgb, pal_warm) = warning_severity_palette(spec.severity);

        if !foc {
            self.ribbons.push_rounded_rect_fill(
                40.0,
                cy - 14.0,
                42.5,
                cy + 14.0,
                1.2,
                rgba(pal_rgb, 0.52 * vis),
            );
        }

        push_telltale_icon(
            &mut self.ribbons,
            spec.icon,
            78.0,
            cy,
            if compact { 26.0 } else { 28.0 },
            if foc { 2.2 } else { 1.9 },
            rgba(pal_rgb, (if foc { 1.0 } else { 0.68 }) * vis),
        );

        self.text.push_truncated(
            spec.title,
            504.0,
            [114.0, cy + row.title_dy],
            if foc {
                FontWeight::Semibold
            } else {
                FontWeight::Medium
            },
            if foc {
                if compact { 24.0 } else { 25.0 }
            } else if compact {
                22.0
            } else {
                23.0
            },
            TextAlign::Left,
            if foc {
                rgba(RGB_WHITE, text_a)
            } else {
                rgba(RGB_SILVER_COOL, 0.74 * text_a)
            },
        );

        self.text.push_truncated(
            spec.action,
            512.0,
            [114.0, cy + row.action_dy],
            FontWeight::Regular,
            19.5,
            TextAlign::Left,
            if foc {
                rgba(pal_warm, text_a)
            } else {
                rgba(RGB_SLATE_LIGHT, 0.78 * text_a)
            },
        );

        self.text.push_text(
            spec.severity.tag(),
            722.0,
            cy,
            FontWeight::Semibold,
            18.0,
            TextAlign::Right,
            rgba(pal_rgb, (if foc { 1.0 } else { 0.56 }) * text_a),
        );

        self.text.push_text(
            "›",
            754.0,
            cy,
            FontWeight::Regular,
            26.0,
            TextAlign::Right,
            if foc {
                rgba(RGB_WHITE, 0.88 * text_a)
            } else {
                rgba(RGB_SLATE_LIGHT, 0.42 * text_a)
            },
        );

        if row.draw_separator {
            let sep_y = cy + row.row_pitch * 0.5;
            let sep_col = [1.0, 1.0, 1.0, 0.06 * vis];
            self.ribbons
                .push_gradient_rect(54.0, sep_y, 754.0, sep_y + 1.0, sep_col, sep_col);
        }
    }

    fn draw_warning_list_scrollbar(
        &mut self,
        count: usize,
        vis_rows: usize,
        scroll_top: usize,
        max_scroll: usize,
        vis: f32,
    ) {
        let track_y0 = 84.0;
        let track_h = 330.0;
        self.ribbons.push_rounded_rect_fill(
            773.0,
            track_y0,
            776.0,
            track_y0 + track_h,
            1.5,
            [1.0, 1.0, 1.0, 0.12 * vis],
        );
        let thumb_h = (track_h * (vis_rows as f32 / count as f32)).clamp(36.0, track_h);
        let frac = (scroll_top as f32) / (max_scroll.max(1) as f32);
        let thumb_y0 = track_y0 + frac * (track_h - thumb_h);
        self.ribbons.push_rounded_rect_fill(
            773.0,
            thumb_y0,
            776.0,
            thumb_y0 + thumb_h,
            1.5,
            rgba(RGB_SILVER_COOL, 0.68 * vis),
        );
    }

    /// Full-width `Warning Detail` (`NavRoute::VehicleWarningDetail(id)`).
    pub(super) fn draw_vehicle_warning_detail(
        &mut self,
        f: &KodoFrameState,
        id: WarningId,
        style: VehicleStyle,
    ) {
        let vis = style.vis;
        let text_a = style.text_a;
        let day_boost = style.day_boost;
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (400.0, 66.0),
            span_radius: 368.0,
            taper_power: 1.0,
            half_w: 1.2,
            falloff_rate: 1.0,
            color: [1.0, 1.0, 1.0, 0.12 * vis],
            steps: 24,
        });

        if f.warnings.is_empty() || !f.warnings.contains(id) {
            self.draw_empty_warnings_body(style);
            return;
        }

        let spec = id.spec();
        let (pal_rgb, pal_warm) = warning_severity_palette(spec.severity);

        // Ambient severity bloom behind header
        self.ribbons.push_radial_glow(
            260.0,
            180.0,
            290.0,
            0.022,
            rgba(pal_rgb, (0.095 * vis * day_boost).min(1.0)),
        );

        // Left severity vertical spine + glow
        self.ribbons.push_radial_glow(
            62.0,
            172.0,
            32.0,
            0.045,
            rgba(pal_rgb, (0.20 * vis * day_boost).min(1.0)),
        );
        self.ribbons
            .push_rounded_rect_fill(52.0, 102.0, 55.5, 236.0, 1.8, rgba(pal_rgb, vis));

        // 42 px procedural vector telltale + severity eyebrow + bold 28 px title
        push_telltale_icon(
            &mut self.ribbons,
            spec.icon,
            94.0,
            130.0,
            42.0,
            2.3,
            rgba(pal_rgb, vis),
        );
        self.text.push_text(
            spec.eyebrow,
            132.0,
            114.0,
            FontWeight::Semibold,
            18.0,
            TextAlign::Left,
            rgba(pal_rgb, text_a),
        );
        self.text.push_truncated(
            spec.title,
            620.0,
            [132.0, 148.0],
            FontWeight::Semibold,
            28.0,
            TextAlign::Left,
            rgba(RGB_WHITE, text_a),
        );

        // Always-readable prominent Action Directive block (zero > 5 mph lockout)
        self.text.push_truncated(
            spec.action,
            672.0,
            [76.0, 212.0],
            FontWeight::Semibold,
            24.0,
            TextAlign::Left,
            rgba(pal_warm, text_a),
        );

        // Severity-tinted horizontal tapered hairline
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (406.0, 250.0),
            span_radius: 330.0,
            taper_power: 1.2,
            half_w: 1.6,
            falloff_rate: 1.2,
            color: rgba(pal_rgb, 0.26 * vis),
            steps: 24,
        });

        // Clean-room owner guidance copy wrapped cleanly within 4 lines (zero heap allocation)
        self.text.push_wrapped(
            spec.guidance,
            crate::msdf::TextWrap {
                max_w: 668.0,
                max_lines: 4,
                line_height: 31.0,
            },
            [76.0, 282.0],
            FontWeight::Regular,
            22.0,
            TextAlign::Left,
            rgba(RGB_SILVER_COOL, 0.90 * text_a),
        );

        // Bottom subsystem label & Prev / Next Commander scrubbing hint
        self.text.push_truncated(
            spec.subsystem,
            440.0,
            [76.0, 438.0],
            FontWeight::Regular,
            18.0,
            TextAlign::Left,
            rgba(RGB_SLATE_LIGHT, 0.82 * text_a),
        );
        if f.warnings.count() > 1 {
            self.text.push_text(
                "‹ Prev   ·   Next ›",
                744.0,
                438.0,
                FontWeight::Medium,
                18.0,
                TextAlign::Right,
                rgba(RGB_SKY_BRIGHT, 0.88 * text_a),
            );
        }
    }
}
