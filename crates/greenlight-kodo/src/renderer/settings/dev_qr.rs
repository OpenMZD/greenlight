//! PASS 6b: Developer Options contextual footer whisper and iPhone QR Home Wi-Fi Setup view.
//!
//! Zero new GLES2 shaders, zero per-frame allocations, and row-run-length quad merging so a
//! 29x29 V3 (or 33x33 V4) QR matrix draws in ~200-260 quads (< 1,600 verts, 1 draw call).

use core::fmt::Write;

use super::SettingsPaneContext;
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::BeamSpec;
use crate::renderer::{KodoRenderer, format_mm_ss};
use crate::state::{
    DEV_DEFAULT_AP_SSID, DEV_DEFAULT_HOST_PORT, DevQrPhase, KodoEngine, KodoFrameState,
};
use crate::tokens::{
    FONT_BODY, FONT_CTA, FONT_HEADING, FONT_MICRO, RGB_AMBER_FOCUS, RGB_AMBER_WARM,
    RGB_EMERALD_DOT, RGB_FILAMENT_ICE, RGB_ICE_CYAN, RGB_MINT_CONNECTED, RGB_MINT_GLOW,
    RGB_SLATE_LIGHT, RGB_TEXT_BODY, RGB_TEXT_HINT, RGB_WHITE, SCREEN_CENTER_X, STROKE_HAIRLINE,
    rgba,
};

const QR_CARD_X0: f32 = 73.0;
const QR_CARD_Y0: f32 = 137.0;
const QR_CARD_X1: f32 = 295.0;
const QR_CARD_Y1: f32 = 359.0;
const QR_CARD_CX: f32 = 184.0;
const QR_CARD_CY: f32 = 248.0;
const QR_CARD_RADIUS: f32 = 14.0;
const QR_CARD_SIDE_PX: usize = 222;
const QR_QUIET_MODULES_BOTH_SIDES: usize = 8; // >= 4.0-module ISO/IEC 18004 quiet zone per side
const QR_DIVIDER_X: f32 = 342.0;
const QR_RIGHT_X: f32 = 382.0;
const QR_RIGHT_STEP_TEXT_X: f32 = 410.0;
const QR_RIGHT_STATUS_X: f32 = 408.0;
const QR_RIGHT_EDGE_X: f32 = 744.0;
const QR_RIGHT_STEP_MAX_W: f32 = 340.0;

impl KodoRenderer {
    /// Unfeathered contextual bottom whisper line (`y = 448`) for `NavRoute::SettingsDeveloper`.
    pub(super) fn draw_dev_footer_whisper(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
    ) {
        if ctx.browse_alpha <= 0.015 {
            return;
        }
        let Some(whisper) = engine.dev_footer_whisper() else {
            return;
        };
        let pane_mvp = f.pose_set_pane.to_mvp_800x480();
        self.ribbons.clear();
        self.text.clear();
        self.text.push_truncated(
            whisper.as_str(),
            700.0,
            [SCREEN_CENTER_X, 448.0],
            FontWeight::Regular,
            FONT_MICRO,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, 0.80 * ctx.browse_alpha),
        );
        self.flush_text(&pane_mvp, false);
    }

    /// Spatial split iPhone QR Wi-Fi & SSH setup view (`NavRoute::SettingsDevWifiQr`).
    pub(super) fn draw_settings_dev_qr(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
    ) {
        let a = ctx.browse_alpha;
        if a <= 0.015 {
            return;
        }
        let pane_mvp = f.pose_set_pane.to_mvp_800x480();
        self.ribbons.clear();
        self.text.clear();

        self.draw_dev_qr_left_card(engine, a);

        // Tapered vertical spatial divider (`x = 342, y = 248`)
        self.ribbons.push_tapered_v_beam(BeamSpec {
            center: (QR_DIVIDER_X, QR_CARD_CY),
            span_radius: 128.0,
            taper_power: 1.65,
            half_w: 1.8,
            falloff_rate: 1.55,
            color: rgba(RGB_FILAMENT_ICE, (0.18 * a * ctx.day_boost).min(1.0)),
            steps: 20,
        });

        self.draw_dev_qr_right_steps(engine, f, ctx, a);

        self.flush_ribbons(&pane_mvp, false);
        self.flush_text(&pane_mvp, false);
    }

    fn draw_dev_qr_left_card(&mut self, engine: &KodoEngine, a: f32) {
        let qr = &engine.dev_state().qr;
        // High-contrast off-white quiet-zone card (prevents TN-LVDS bloom bleed into finder rings)
        self.ribbons.push_rounded_rect_fill(
            QR_CARD_X0,
            QR_CARD_Y0,
            QR_CARD_X1,
            QR_CARD_Y1,
            QR_CARD_RADIUS,
            [0.965, 0.975, 0.985, a],
        );

        let dim = qr.matrix.dim as usize;
        if dim > 0
            && let Some(raw_pitch) = QR_CARD_SIDE_PX.checked_div(dim + QR_QUIET_MODULES_BOTH_SIDES)
        {
            let pitch = raw_pitch.max(4) as f32;
            let mat_px = pitch * (dim as f32);
            let qx0 = (QR_CARD_CX - mat_px * 0.5).round();
            let qy0 = (QR_CARD_CY - mat_px * 0.5).round();
            let dark_col = [0.020, 0.027, 0.039, a]; // #05070A (> 18:1 contrast on #F6F9FB)
            for row in 0..dim {
                let y0 = qy0 + (row as f32) * pitch;
                let y1 = y0 + pitch;
                let mut col = 0usize;
                while col < dim {
                    if !qr.matrix.module(row, col) {
                        col += 1;
                        continue;
                    }
                    let start = col;
                    while col < dim && qr.matrix.module(row, col) {
                        col += 1;
                    }
                    let x0 = qx0 + (start as f32) * pitch;
                    let x1 = qx0 + (col as f32) * pitch;
                    self.ribbons
                        .push_gradient_rect(x0, y0, x1, y1, dark_col, dark_col);
                }
            }
        } else {
            self.text.push_text(
                "Preparing QR…",
                QR_CARD_CX,
                QR_CARD_CY,
                FontWeight::Medium,
                FONT_MICRO,
                TextAlign::Center,
                [0.14, 0.19, 0.25, 0.85 * a],
            );
        }

        // Readable manual fallback below card (host:port + optional short code)
        let host_port = if qr.host_port.is_empty() {
            DEV_DEFAULT_HOST_PORT
        } else {
            qr.host_port.as_str()
        };
        self.text.push_truncated(
            host_port,
            276.0,
            [QR_CARD_CX, 392.0],
            FontWeight::Regular,
            FONT_MICRO,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, 0.88 * a),
        );
        if !qr.short_code.is_empty() {
            self.str_buf.clear();
            let _ = write!(self.str_buf, "Code: {}", qr.short_code.as_str());
            self.text.push_truncated(
                self.str_buf.as_str(),
                276.0,
                [QR_CARD_CX, 422.0],
                FontWeight::Medium,
                FONT_MICRO,
                TextAlign::Center,
                rgba(RGB_SLATE_LIGHT, 0.92 * a),
            );
        }
    }

    fn draw_dev_qr_right_steps(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
        a: f32,
    ) {
        let dev = engine.dev_state();
        let qr = &dev.qr;
        let ap_ssid = if qr.ap_ssid.is_empty() {
            DEV_DEFAULT_AP_SSID
        } else {
            qr.ap_ssid.as_str()
        };

        // Heading
        self.text.push_text(
            "Set Up Home Wi-Fi",
            QR_RIGHT_X,
            128.0,
            FontWeight::Medium,
            FONT_HEADING,
            TextAlign::Left,
            rgba(RGB_WHITE, a),
        );

        // Step 1: Join car's SoftAP SSID (wraps cleanly to 2 lines when SSID is long)
        self.text.push_text(
            "1.",
            QR_RIGHT_X,
            184.0,
            FontWeight::Medium,
            FONT_BODY,
            TextAlign::Left,
            rgba(RGB_ICE_CYAN, a),
        );
        let has_wifi_suffix = ap_ssid.ends_with("Wi-Fi");
        self.str_buf.clear();
        if has_wifi_suffix {
            let _ = write!(self.str_buf, "Join {ap_ssid}");
        } else {
            let _ = write!(self.str_buf, "Join {ap_ssid} Wi-Fi");
        }
        let step1_one_line_w =
            self.text
                .measure_width(self.str_buf.as_str(), FontWeight::Medium, FONT_BODY);
        if step1_one_line_w <= QR_RIGHT_STEP_MAX_W {
            self.text.push_text(
                self.str_buf.as_str(),
                QR_RIGHT_STEP_TEXT_X,
                184.0,
                FontWeight::Medium,
                FONT_BODY,
                TextAlign::Left,
                rgba(RGB_WHITE, a),
            );
        } else {
            self.str_buf.clear();
            let _ = write!(self.str_buf, "Join {ap_ssid}");
            self.text.push_truncated(
                self.str_buf.as_str(),
                QR_RIGHT_STEP_MAX_W,
                [QR_RIGHT_STEP_TEXT_X, 184.0],
                FontWeight::Medium,
                FONT_BODY,
                TextAlign::Left,
                rgba(RGB_WHITE, a),
            );
            self.text.push_text(
                if has_wifi_suffix {
                    "on your iPhone"
                } else {
                    "Wi-Fi on your iPhone"
                },
                QR_RIGHT_STEP_TEXT_X,
                212.0,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Left,
                rgba(RGB_TEXT_BODY, 0.88 * a),
            );
        }

        // Step 2: Scan QR code
        self.text.push_text(
            "2.",
            QR_RIGHT_X,
            252.0,
            FontWeight::Medium,
            FONT_BODY,
            TextAlign::Left,
            rgba(RGB_ICE_CYAN, a),
        );
        self.text.push_text(
            "Scan QR code with iPhone",
            QR_RIGHT_STEP_TEXT_X,
            252.0,
            FontWeight::Regular,
            FONT_BODY,
            TextAlign::Left,
            rgba(RGB_TEXT_BODY, a),
        );

        // Live status row (`y = 316`)
        self.draw_dev_qr_status_row(dev, f, a);

        // Bottom focused unboxed action (`Cancel` or `Done` on Saved)
        let action_label = if qr.phase == DevQrPhase::Saved {
            "Done"
        } else {
            "Cancel"
        };
        self.ribbons.push_gaussian_aura(
            434.0,
            398.0,
            72.0,
            24.0,
            rgba(RGB_FILAMENT_ICE, (0.14 * a * ctx.day_boost).min(1.0)),
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (434.0, 426.0),
            span_radius: 62.0,
            taper_power: STROKE_HAIRLINE,
            half_w: 4.4,
            falloff_rate: 1.25,
            color: [0.94, 0.97, 1.0, (0.84 * a * ctx.day_boost).min(1.0)],
            steps: 24,
        });
        self.text.push_text(
            action_label,
            QR_RIGHT_X,
            398.0,
            FontWeight::Medium,
            FONT_CTA,
            TextAlign::Left,
            rgba(RGB_WHITE, a),
        );
    }

    fn draw_dev_qr_status_row(
        &mut self,
        dev: &crate::state::DevSettingsState,
        f: &KodoFrameState,
        a: f32,
    ) {
        let qr = &dev.qr;
        let status_y = 316.0;
        let disc_x = 390.0;
        match qr.phase {
            DevQrPhase::Waiting | DevQrPhase::Inactive => {
                let breath = 0.5 + 0.5 * (f.time_s * 3.8).sin();
                self.ribbons.push_disc(
                    disc_x,
                    status_y,
                    5.0,
                    rgba(RGB_MINT_GLOW, (0.56 + 0.40 * breath) * a),
                );
                self.text.push_text(
                    "Waiting for iPhone…",
                    QR_RIGHT_STATUS_X,
                    status_y,
                    FontWeight::Medium,
                    FONT_BODY,
                    TextAlign::Left,
                    rgba(RGB_MINT_GLOW, a),
                );
                format_mm_ss(&mut self.str_buf, qr.remaining_s.ceil());
                self.text.push_text(
                    self.str_buf.as_str(),
                    QR_RIGHT_EDGE_X,
                    status_y,
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Right,
                    rgba(RGB_TEXT_HINT, 0.88 * a),
                );
            }
            DevQrPhase::PageOpened => {
                self.ribbons
                    .push_disc(disc_x, status_y, 5.0, rgba(RGB_ICE_CYAN, a));
                self.text.push_text(
                    "iPhone connected",
                    QR_RIGHT_STATUS_X,
                    status_y,
                    FontWeight::Medium,
                    FONT_BODY,
                    TextAlign::Left,
                    rgba(RGB_ICE_CYAN, a),
                );
                format_mm_ss(&mut self.str_buf, qr.remaining_s.ceil());
                self.text.push_text(
                    self.str_buf.as_str(),
                    QR_RIGHT_EDGE_X,
                    status_y,
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Right,
                    rgba(RGB_TEXT_HINT, 0.88 * a),
                );
            }
            DevQrPhase::Saved => {
                self.ribbons
                    .push_disc(disc_x, status_y, 5.0, rgba(RGB_EMERALD_DOT, a));
                self.str_buf.clear();
                if dev.configured_ssid.is_empty() {
                    let _ = write!(self.str_buf, "Saved");
                } else {
                    let _ = write!(self.str_buf, "Saved · {}", dev.configured_ssid.as_str());
                }
                self.text.push_truncated(
                    self.str_buf.as_str(),
                    336.0,
                    [QR_RIGHT_STATUS_X, status_y],
                    FontWeight::Medium,
                    FONT_BODY,
                    TextAlign::Left,
                    rgba(RGB_MINT_CONNECTED, a),
                );
            }
            DevQrPhase::Failed => {
                self.ribbons
                    .push_disc(disc_x, status_y, 5.0, rgba(RGB_AMBER_FOCUS, a));
                self.str_buf.clear();
                if qr.error.is_empty() {
                    let _ = write!(self.str_buf, "Setup failed");
                } else {
                    let _ = write!(self.str_buf, "Failed · {}", qr.error.as_str());
                }
                self.text.push_truncated(
                    self.str_buf.as_str(),
                    336.0,
                    [QR_RIGHT_STATUS_X, status_y],
                    FontWeight::Medium,
                    FONT_BODY,
                    TextAlign::Left,
                    rgba(RGB_AMBER_WARM, a),
                );
            }
        }
    }
}
