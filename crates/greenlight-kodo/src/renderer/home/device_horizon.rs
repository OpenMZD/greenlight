//! Home Layer B (Spatial Device Horizon carousel) and Layer C (In-Place Bluetooth Pairing).

use core::fmt::Write;

use super::{HomeChoreography, JUST_PAIRED_HINT_COPY};
use crate::layout::{PAIRING_CTA_RETRY_Y, PAIRING_CTA_STOP_Y, device_dot_x};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::{
    BeamSpec, EmblemStyle, PhoneGlyphState, PhoneGlyphStyle, smoothstep,
};
use crate::state::{KodoEngine, KodoFrameState, ease_out_cubic_01, ease_out_quart_01};
use crate::tokens::{
    DEVICE_DOT_HEIGHT, DEVICE_DOT_Y, FONT_ACTION, FONT_BODY_LG, FONT_CAPTION, FONT_HERO_PAIR,
    FONT_MICRO, FONT_SUBHEAD, RGB_ICE_CYAN, RGB_MINT_CONNECTED, RGB_MINT_GLOW, RGB_SLATE_LIGHT,
    RGB_TEXT_BODY, RGB_TEXT_HINT, RGB_TEXT_SUB, RGB_WHITE, SCREEN_CENTER_X, STROKE_HAIRLINE,
    SUB_HORIZON_Y, rgba,
};

impl KodoRenderer {
    /// Layer B: Spatial Device Horizon rising from below the Horizon on Down-Bump.
    pub(super) fn draw_home_device_horizon(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ch: &HomeChoreography,
        day_boost: f32,
    ) {
        let dev_layer_a = smoothstep(0.18, 0.96, ch.dive) * ch.text_alpha;
        let carousel_a = dev_layer_a * (1.0 - smoothstep(0.0, 0.48, ch.pair_m));
        if carousel_a <= 0.01 {
            return;
        }
        let devices = engine.paired_devices();
        let rise_y =
            (1.0 - ease_out_quart_01(ch.dive) - (f.pairing.dive_s - ch.dive).clamp(-0.08, 0.08))
                * 96.0;
        let total_stops = devices.len() + 1; // [paired phones..., Pair Phone]

        for idx in 0..total_stops {
            let dist = idx as f32 - f.pairing.dev_pos_s;
            let abs_d = dist.abs();
            if abs_d > 1.75 {
                continue;
            }
            let foc = (1.0 - abs_d).max(0.0);
            let x = 400.0 + dist * 320.0;
            let y = 216.0 + abs_d * 16.0 + rise_y;
            let sc = 0.545 + 0.455 * ease_out_cubic_01(foc);
            let bezel_fade = smoothstep(12.0, 92.0, x) * smoothstep(788.0, 708.0, x);
            let a = (0.44 + 0.56 * ease_out_cubic_01(foc)) * bezel_fade * carousel_a;
            let is_pair = idx >= devices.len();

            if foc > 0.15 {
                let glyph_a = a * smoothstep(0.15, 0.95, foc);
                let gy = 142.0 + rise_y * 0.6;
                if is_pair {
                    self.ribbons.push_bt_rune_only(
                        x,
                        gy,
                        1.14,
                        [0.490, 0.827, 0.988],
                        glyph_a * day_boost,
                    );
                } else if devices.get(idx).is_some() {
                    let state = if engine.is_device_carplay_connected(idx) {
                        PhoneGlyphState::Connected
                    } else if engine.is_device_carplay_connecting(idx) {
                        PhoneGlyphState::Connecting
                    } else {
                        PhoneGlyphState::Idle
                    };
                    self.ribbons.push_phone_glyph(PhoneGlyphStyle {
                        center: (x, gy),
                        scale: 1.14,
                        color: [1.0, 1.0, 1.0, glyph_a],
                        state,
                        t_sec: f.time_s,
                    });
                }
            }

            let title = if is_pair {
                "Pair Phone"
            } else {
                devices[idx].name.as_str()
            };
            let title_col = if is_pair {
                [0.490, 0.827, 0.988, a]
            } else {
                [1.0, 1.0, 1.0, a]
            };
            let title_w = if foc > 0.5 {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            };
            let title_sz = (44.0 * sc).round();
            let max_w = 156.0 + 264.0 * foc;
            self.text.push_truncated(
                title,
                max_w,
                [x, y],
                title_w,
                title_sz,
                TextAlign::Center,
                title_col,
            );
        }

        self.draw_home_device_subtitle(engine, f, rise_y, carousel_a);

        // Bottom device stop capsule dots (y = 434, pitch = 26)
        for idx in 0..total_stops {
            let df = (1.0 - (idx as f32 - f.pairing.dev_pos_s).abs()).max(0.0);
            let w = DEVICE_DOT_HEIGHT + df * 15.8;
            self.ribbons.push_capsule_dot(
                device_dot_x(idx, total_stops),
                DEVICE_DOT_Y,
                w,
                DEVICE_DOT_HEIGHT,
                rgba(RGB_WHITE, (0.36 + 0.60 * df) * carousel_a),
            );
        }
    }

    fn draw_home_device_subtitle(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        rise_y: f32,
        carousel_a: f32,
    ) {
        let devices = engine.paired_devices();
        let foc_idx = f.pairing.dev_idx.min(devices.len());
        if foc_idx >= devices.len() {
            self.text.push_text(
                "Wireless CarPlay",
                SCREEN_CENTER_X,
                SUB_HORIZON_Y + rise_y * 0.35,
                FontWeight::Regular,
                FONT_CAPTION,
                TextAlign::Center,
                rgba(RGB_TEXT_HINT, 0.88 * carousel_a),
            );
        } else if devices.get(foc_idx).is_some() {
            if engine.is_device_carplay_connected(foc_idx) {
                self.text.push_text(
                    "Connected  ·  CarPlay",
                    SCREEN_CENTER_X,
                    SUB_HORIZON_Y + rise_y * 0.35,
                    FontWeight::Medium,
                    FONT_BODY_LG,
                    TextAlign::Center,
                    rgba(RGB_MINT_CONNECTED, carousel_a),
                );
            } else if engine.is_device_carplay_connecting(foc_idx) {
                self.text.push_text(
                    "Starting CarPlay…",
                    SCREEN_CENTER_X,
                    SUB_HORIZON_Y + rise_y * 0.35,
                    FontWeight::Medium,
                    FONT_BODY_LG,
                    TextAlign::Center,
                    rgba(RGB_MINT_GLOW, carousel_a),
                );
                if f.pairing.just_paired_hint {
                    self.text.push_text(
                        JUST_PAIRED_HINT_COPY,
                        SCREEN_CENTER_X,
                        358.0 + rise_y * 0.35,
                        FontWeight::Regular,
                        FONT_MICRO,
                        TextAlign::Center,
                        rgba(RGB_TEXT_HINT, 0.86 * carousel_a),
                    );
                }
                let cancel_y = if f.pairing.just_paired_hint {
                    392.0
                } else {
                    362.0
                };
                self.text.push_text(
                    "Cancel",
                    SCREEN_CENTER_X,
                    cancel_y + rise_y * 0.35,
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Center,
                    rgba(RGB_SLATE_LIGHT, 0.84 * carousel_a),
                );
            } else {
                self.text.push_text(
                    "CarPlay",
                    SCREEN_CENTER_X,
                    SUB_HORIZON_Y + rise_y * 0.35,
                    FontWeight::Regular,
                    FONT_CAPTION,
                    TextAlign::Center,
                    rgba(RGB_TEXT_HINT, 0.86 * carousel_a),
                );
            }
        }
    }

    /// Layer C: Bloomed in-place Pairing View on the exact same Curved Horizon.
    pub(super) fn draw_home_pairing_layer(
        &mut self,
        f: &KodoFrameState,
        ch: &HomeChoreography,
        day_boost: f32,
    ) {
        let dev_layer_a = smoothstep(0.18, 0.96, ch.dive) * ch.text_alpha;
        let pair_vis = dev_layer_a * smoothstep(0.22, 1.0, ch.pair_m);
        if pair_vis <= 0.01 {
            return;
        }
        let lift_y = (1.0 - ease_out_cubic_01(pair_vis)) * 12.0;
        let session = f.pairing.visual_session;
        let em_rgb = if session.is_active() {
            RGB_ICE_CYAN
        } else {
            [0.745, 0.800, 0.870]
        };
        self.ribbons.push_bt_pairing_emblem(EmblemStyle {
            center: (SCREEN_CENTER_X, 142.0 + lift_y),
            scale: 1.26,
            t_sec: f.time_s,
            active: session.is_active(),
            rgb: em_rgb,
            alpha: pair_vis * day_boost,
        });
        self.text.push_text(
            "Pair Phone",
            SCREEN_CENTER_X,
            214.0 + lift_y,
            FontWeight::Medium,
            FONT_HERO_PAIR,
            TextAlign::Center,
            rgba(RGB_WHITE, pair_vis),
        );
        if !session.is_expired() {
            self.text.push_text(
                "On phone: Settings  ›  Bluetooth",
                SCREEN_CENTER_X,
                314.0 + lift_y,
                FontWeight::Regular,
                FONT_BODY_LG,
                TextAlign::Center,
                rgba(RGB_TEXT_BODY, 0.94 * pair_vis),
            );
            self.str_buf.clear();
            let bt_name = if f.pairing.adapter_name.is_empty() {
                "Mazda Greenlight"
            } else {
                f.pairing.adapter_name.as_str()
            };
            let _ = write!(self.str_buf, "Select \"{bt_name}\"");
            self.text.push_truncated(
                self.str_buf.as_str(),
                720.0,
                [SCREEN_CENTER_X, 352.0 + lift_y],
                FontWeight::Medium,
                FONT_BODY_LG,
                TextAlign::Center,
                rgba(RGB_ICE_CYAN, pair_vis),
            );
        }
        if session.is_active() {
            let rem = crate::state::format_mm_ss(session.remaining_s().ceil());
            self.text.push_text(
                rem.as_str(),
                370.0,
                PAIRING_CTA_STOP_Y,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Right,
                rgba(RGB_TEXT_HINT, 0.90 * pair_vis),
            );
            self.text.push_text(
                "·",
                388.0,
                PAIRING_CTA_STOP_Y,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Center,
                rgba(RGB_TEXT_HINT, 0.72 * pair_vis),
            );
            self.text.push_text(
                "Stop",
                440.0,
                PAIRING_CTA_STOP_Y,
                FontWeight::Medium,
                FONT_ACTION,
                TextAlign::Center,
                rgba(RGB_WHITE, pair_vis),
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (440.0, PAIRING_CTA_STOP_Y + 22.0),
                span_radius: 44.0,
                taper_power: STROKE_HAIRLINE,
                half_w: 4.2,
                falloff_rate: 1.25,
                color: [0.94, 0.97, 1.0, 0.82 * pair_vis * day_boost],
                steps: 24,
            });
        } else if session.is_expired() {
            self.text.push_text(
                "Pairing timed out",
                SCREEN_CENTER_X,
                330.0 + lift_y,
                FontWeight::Regular,
                FONT_BODY_LG,
                TextAlign::Center,
                rgba(RGB_TEXT_SUB, 0.88 * pair_vis),
            );
            self.text.push_text(
                "Pair Again",
                SCREEN_CENTER_X,
                PAIRING_CTA_RETRY_Y,
                FontWeight::Medium,
                FONT_SUBHEAD,
                TextAlign::Center,
                rgba(RGB_MINT_CONNECTED, pair_vis),
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (SCREEN_CENTER_X, PAIRING_CTA_RETRY_Y + 22.0),
                span_radius: 78.0,
                taper_power: STROKE_HAIRLINE,
                half_w: 4.2,
                falloff_rate: 1.25,
                color: rgba(RGB_MINT_CONNECTED, 0.80 * pair_vis * day_boost),
                steps: 24,
            });
        }
    }
}
