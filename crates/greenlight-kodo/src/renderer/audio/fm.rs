//! FM Radio preset starlight nodes, RDS typography, frequency scale, and preset strip.

use core::fmt::Write;

use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{BeamSpec, RibbonBatcher};
use crate::renderer::{KodoRenderer, day_mix};
use crate::state::{KodoEngine, KodoFrameState, freq_to_x, preset_center_x};
use crate::tokens::{
    EDGE_MARGIN_LEFT_X, EDGE_MARGIN_RIGHT_X, FONT_ACTION, FONT_BODY, FONT_BODY_LG, FONT_CAPTION,
    FONT_CTA, FONT_HEADING, FONT_MICRO, FONT_TITLE, HINGE_HOME_Y, RGB_MINT_BRIGHT, RGB_MINT_GLOW,
    RGB_SILVER_COOL, RGB_TEXT_BODY, RGB_TEXT_HINT, RGB_TEXT_MUTED, RGB_WHITE, SCREEN_CENTER_X,
    SUB_HORIZON_Y, rgba,
};

impl KodoRenderer {
    pub(super) fn draw_fm_preset_nodes(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        fm_only: f32,
        live_amp: f32,
        fm_rgb: [f32; 3],
        fm_vis: f32,
        day_boost: f32,
    ) {
        let presets = engine.fm_presets();
        let node_xs = [70.7f32, 119.2, 174.7, 230.1, 313.3, 562.9];
        for (idx, &nx) in node_xs.iter().enumerate() {
            let actual_x = presets.get(idx).map(|p| freq_to_x(p.freq)).unwrap_or(nx);
            let ny = RibbonBatcher::silk_wave_y(
                actual_x,
                HINGE_HOME_Y,
                f.audio.fm_needle_x,
                live_amp,
                f.time_s,
            );
            let boost = (-(f.audio.fm_needle_x - actual_x).abs() * 0.12).exp();
            let a_base = fm_only * fm_vis * day_boost * 0.92;
            self.ribbons.push_radial_glow(
                actual_x,
                ny,
                22.0,
                0.14,
                [
                    fm_rgb[0],
                    fm_rgb[1],
                    fm_rgb[2],
                    (0.14 + 0.22 * boost) * a_base,
                ],
            );
            self.ribbons.push_radial_glow(
                actual_x,
                ny,
                9.0,
                0.58,
                [1.0, 1.0, 1.0, (0.55 + 0.45 * boost) * a_base],
            );
        }

        // Active preset floor focus beam + soft glow
        let p_vis = (1.0 - f.audio.fm_fine_w) * fm_only * fm_vis;
        if p_vis > 0.01 {
            self.ribbons.push_gaussian_aura(
                f.audio.fm_preset_x,
                398.0,
                68.0,
                40.0,
                [
                    (f.col_a[0] + 0.22).min(1.0),
                    (f.col_a[1] + 0.22).min(1.0),
                    (f.col_a[2] + 0.22).min(1.0),
                    0.12 * p_vis,
                ],
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (f.audio.fm_preset_x, 438.0),
                span_radius: 54.0,
                taper_power: 1.5,
                half_w: 4.4,
                falloff_rate: 1.25,
                color: [0.96, 0.98, 1.0, 0.68 * p_vis * day_boost],
                steps: 20,
            });
        }
    }

    pub(super) fn draw_fm_unavailable_state(&mut self, f: &KodoFrameState, plane_alpha: f32) {
        self.text.push_text(
            "FM Radio Unavailable",
            SCREEN_CENTER_X,
            196.0,
            FontWeight::Medium,
            FONT_HEADING,
            TextAlign::Center,
            rgba(RGB_WHITE, plane_alpha),
        );
        self.text.push_text(
            "Requires Live USB Try with NA tuner & Bose",
            SCREEN_CENTER_X,
            SUB_HORIZON_Y,
            FontWeight::Regular,
            FONT_CAPTION,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, day_mix(0.86, 0.96, f.day_w) * plane_alpha),
        );
    }

    pub(super) fn draw_fm_hero_and_rds(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        is_fine: bool,
        plane_alpha: f32,
    ) {
        self.str_buf.clear();
        let _ = write!(self.str_buf, "{:.1}", f.audio.tuned_freq);
        let freq_w = self
            .text
            .measure_width(self.str_buf.as_str(), FontWeight::Medium, 76.0);
        self.text.push_text(
            self.str_buf.as_str(),
            EDGE_MARGIN_LEFT_X,
            134.0,
            FontWeight::Medium,
            76.0,
            TextAlign::Left,
            rgba(RGB_WHITE, plane_alpha),
        );
        self.text.push_text(
            "MHz",
            EDGE_MARGIN_LEFT_X + freq_w + 10.0,
            148.0,
            FontWeight::Regular,
            FONT_ACTION,
            TextAlign::Left,
            rgba(RGB_TEXT_MUTED, day_mix(0.80, 0.94, f.day_w) * plane_alpha),
        );

        let live_rds = engine.live_rds().filter(|r| {
            ((r.freq_khz as f32 / 1000.0) - f.audio.tuned_freq).abs() < 0.06
                && (!r.ps.as_str().is_empty()
                    || !r.pty.as_str().is_empty()
                    || !r.rt.as_str().is_empty())
        });
        let (ps, pty, rt) = if let Some(rds) = live_rds {
            let ps = if !rds.ps.as_str().is_empty() {
                rds.ps.as_str()
            } else if rds.stereo {
                "FM STEREO"
            } else {
                "FM"
            };
            let pty = if !rds.pty.as_str().is_empty() {
                rds.pty.as_str()
            } else {
                "RDS"
            };
            (ps, pty, rds.rt.as_str())
        } else {
            (
                "FM STEREO",
                if is_fine { "FINE TUNE" } else { "PRESETS" },
                "",
            )
        };

        let ps_w = self.text.measure_width(ps, FontWeight::Medium, FONT_TITLE);
        self.text.push_text(
            ps,
            EDGE_MARGIN_RIGHT_X,
            108.0,
            FontWeight::Medium,
            FONT_TITLE,
            TextAlign::Right,
            rgba(RGB_WHITE, plane_alpha),
        );
        let pty_col = if is_fine {
            rgba(RGB_MINT_GLOW, plane_alpha)
        } else {
            rgba(RGB_SILVER_COOL, day_mix(0.78, 0.92, f.day_w) * plane_alpha)
        };
        if !pty.is_empty() {
            self.text.push_text(
                pty,
                EDGE_MARGIN_RIGHT_X - ps_w - 14.0,
                112.0,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Right,
                pty_col,
            );
        }
        if !rt.is_empty() {
            self.text.push_wrapped(
                rt,
                crate::msdf::TextWrap {
                    max_w: 440.0,
                    max_lines: 2,
                    line_height: 31.0,
                },
                [EDGE_MARGIN_RIGHT_X, 152.0],
                FontWeight::Regular,
                FONT_BODY_LG,
                TextAlign::Right,
                rgba(RGB_TEXT_BODY, day_mix(0.90, 0.97, f.day_w) * plane_alpha),
            );
        }
    }

    pub(super) fn draw_fm_scale_and_presets(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        is_fine: bool,
        plane_alpha: f32,
    ) {
        // Frequency scale numerals (88, 92, 96, 100, 104, 108)
        for freq_tick in [88u32, 92, 96, 100, 104, 108] {
            let x = freq_to_x(freq_tick as f32);
            let near = (x - f.audio.fm_needle_x).abs() < 44.0;
            let col = if near {
                rgba(RGB_WHITE, plane_alpha)
            } else {
                rgba(RGB_SILVER_COOL, day_mix(0.58, 0.78, f.day_w) * plane_alpha)
            };
            self.str_buf.clear();
            let _ = write!(self.str_buf, "{freq_tick}");
            self.text.push_text(
                self.str_buf.as_str(),
                x,
                SUB_HORIZON_Y,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Center,
                col,
            );
        }

        if is_fine {
            let fine_col = rgba(RGB_MINT_BRIGHT, plane_alpha);
            self.text.push_text(
                "‹",
                f.audio.fm_needle_x - 30.0,
                HINGE_HOME_Y,
                FontWeight::Regular,
                FONT_ACTION,
                TextAlign::Center,
                fine_col,
            );
            self.text.push_text(
                "›",
                f.audio.fm_needle_x + 30.0,
                HINGE_HOME_Y,
                FontWeight::Regular,
                FONT_ACTION,
                TextAlign::Center,
                fine_col,
            );
        }

        // 6 borderless bottom presets
        let preset_dim = if is_fine {
            day_mix(0.44, 0.62, f.day_w)
        } else {
            1.0
        };
        for (i, p) in engine.fm_presets().iter().enumerate() {
            let cx = preset_center_x(i);
            let is_foc = !is_fine && i == f.audio.preset_idx;
            let a = plane_alpha * preset_dim;
            self.str_buf.clear();
            let _ = write!(self.str_buf, "{:.1}", p.freq);
            let (fw, fsz, fcol) = if is_foc {
                (FontWeight::Medium, FONT_CTA, rgba(RGB_WHITE, a))
            } else {
                (
                    FontWeight::Regular,
                    FONT_BODY,
                    [0.835, 0.875, 0.918, day_mix(0.62, 0.80, f.day_w) * a],
                )
            };
            let freq_y = if p.ps.is_empty() { 398.0 } else { 384.0 };
            self.text.push_text(
                self.str_buf.as_str(),
                cx,
                freq_y,
                fw,
                fsz,
                TextAlign::Center,
                fcol,
            );

            if !p.ps.is_empty() {
                let (pw, pcol) = if is_foc {
                    (
                        FontWeight::Medium,
                        rgba(RGB_WHITE, day_mix(0.92, 0.98, f.day_w) * a),
                    )
                } else {
                    (
                        FontWeight::Regular,
                        [0.740, 0.792, 0.850, day_mix(0.60, 0.78, f.day_w) * a],
                    )
                };
                self.text
                    .push_text(p.ps, cx, 418.0, pw, FONT_MICRO, TextAlign::Center, pcol);
            }
        }
    }
}
