// SPDX-License-Identifier: GPL-3.0-or-later
//! PASS 6b: Wi-Fi & Updates / Developer Options contextual footer whisper and
//! Zero-Box Inverted Obsidian Glass iPhone QR Internet Wi-Fi Setup view.

use core::fmt::Write;

use super::SettingsPaneContext;
use super::qr_art::draw_inverted_smooth_liquid_qr;
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::BeamSpec;
use crate::state::{
    DEV_DEFAULT_AP_SSID, DevQrPhase, DevQrSessionState, KodoEngine, KodoFrameState,
};
use crate::tokens::{
    FONT_BODY, FONT_CTA, FONT_HEADING, FONT_MICRO, RGB_AMBER_FOCUS, RGB_AMBER_WARM,
    RGB_EMERALD_DOT, RGB_FILAMENT_ICE, RGB_ICE_CYAN, RGB_MINT_CONNECTED, RGB_MINT_GLOW,
    RGB_SLATE_LIGHT, RGB_TEXT_BODY, RGB_TEXT_HINT, RGB_WHITE, SCREEN_CENTER_X, rgba,
};

const QR_CENTER_X: f32 = 184.0;
const QR_CENTER_Y: f32 = 232.0;
const QR_TARGET_PX: usize = 204;
const QR_DIVIDER_X: f32 = 342.0;
const QR_DIVIDER_CY: f32 = 248.0;
const QR_RIGHT_X: f32 = 382.0;
const QR_RIGHT_STEP_TEXT_X: f32 = 410.0;
const QR_RIGHT_STATUS_X: f32 = 408.0;
pub(in crate::renderer) const QR_RIGHT_EDGE_X: f32 = 756.0;
pub(in crate::renderer) const QR_RIGHT_STEP_MAX_W: f32 = QR_RIGHT_EDGE_X - QR_RIGHT_STEP_TEXT_X;
const QR_RIGHT_STATUS_MAX_W: f32 = QR_RIGHT_EDGE_X - QR_RIGHT_STATUS_X;
const QR_STATUS_Y: f32 = 306.0;
const QR_ACTION_Y: f32 = 394.0;
pub(in crate::renderer) const DEV_FOOTER_MAX_W: f32 = 700.0;

/// Calm left-stage placeholder text when `qr.matrix.dim == 0`.
pub(in crate::renderer) fn qr_empty_placeholder(qr: &DevQrSessionState) -> &'static str {
    if qr.phase == DevQrPhase::Failed {
        "Setup failed"
    } else if qr.encode_failed {
        "QR unavailable"
    } else if qr.phase == DevQrPhase::Saved {
        "Wi-Fi saved"
    } else {
        "Preparing QR…"
    }
}

impl KodoRenderer {
    /// Unfeathered contextual bottom whisper line (`y = 450`) for `NavRoute::SettingsWifi`
    /// and `NavRoute::SettingsDeveloper` (strictly mutually exclusive with `status_notice` and
    /// `first_boot_notice_visible` which share the exact same `y = 450` baseline).
    pub(super) fn draw_dev_footer_whisper(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
    ) {
        if ctx.browse_alpha <= 0.015
            || !f.status_notice.is_empty()
            || f.confirm.first_boot_notice_visible
        {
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
            DEV_FOOTER_MAX_W,
            [SCREEN_CENTER_X, 450.0],
            FontWeight::Regular,
            FONT_MICRO,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, 0.80 * ctx.browse_alpha),
        );
        self.flush_text(&pane_mvp, false);
    }

    /// Spatial split iPhone QR Internet Wi-Fi setup view (`NavRoute::SettingsDevWifiQr`).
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

        self.draw_dev_qr_left_stage(engine, f, a);

        // Tapered vertical spatial divider (`x = 342, y = 248`)
        self.ribbons.push_tapered_v_beam(BeamSpec {
            center: (QR_DIVIDER_X, QR_DIVIDER_CY),
            span_radius: 128.0,
            taper_power: 1.65,
            half_w: 1.8,
            falloff_rate: 1.55,
            color: rgba(RGB_FILAMENT_ICE, (0.20 * a * ctx.day_boost).min(1.0)),
            steps: 20,
        });

        self.draw_dev_qr_right_steps(engine, f, ctx, a);

        self.flush_ribbons(&pane_mvp, false);
        self.flush_text(&pane_mvp, false);
    }

    fn draw_dev_qr_left_stage(&mut self, engine: &KodoEngine, f: &KodoFrameState, a: f32) {
        let qr = &engine.dev_state().qr;
        if qr.matrix.dim > 0 {
            draw_inverted_smooth_liquid_qr(
                &mut self.ribbons,
                &qr.matrix,
                QR_CENTER_X,
                QR_CENTER_Y,
                QR_TARGET_PX,
                a,
            );
        } else {
            self.ribbons.push_gaussian_aura(
                QR_CENTER_X,
                QR_CENTER_Y,
                124.0,
                124.0,
                [0.008, 0.016, 0.031, 0.94 * a],
            );
            let placeholder = qr_empty_placeholder(qr);
            let placeholder_col = if qr.phase == DevQrPhase::Failed {
                rgba(RGB_AMBER_WARM, 0.88 * a)
            } else if qr.phase == DevQrPhase::Saved {
                rgba(RGB_MINT_CONNECTED, 0.90 * a)
            } else {
                rgba(RGB_TEXT_HINT, 0.85 * a)
            };
            self.text.push_text(
                placeholder,
                QR_CENTER_X,
                QR_CENTER_Y,
                FontWeight::Medium,
                FONT_MICRO,
                TextAlign::Center,
                placeholder_col,
            );
        }

        // Dynamic bookmarkable URL below QR (never hardcoded IP; omitted until daemon sends URL/host)
        if !qr.host_port.is_empty() {
            let hp = qr.host_port.as_str();
            let has_scheme = hp
                .as_bytes()
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
                || hp
                    .as_bytes()
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"));
            let is_mdns_local = hp.eq_ignore_ascii_case("greenlight.local")
                || hp.eq_ignore_ascii_case("http://greenlight.local");
            self.str_buf.clear();
            if is_mdns_local {
                let _ = write!(self.str_buf, "http://greenlight.local");
            } else if has_scheme {
                let _ = write!(self.str_buf, "{hp}");
            } else {
                let _ = write!(self.str_buf, "http://{hp}");
            }
            let primary_y = if is_mdns_local { 392.0 } else { 396.0 };
            self.text.push_truncated(
                self.str_buf.as_str(),
                276.0,
                [QR_CENTER_X, primary_y],
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Center,
                rgba(RGB_SLATE_LIGHT, 0.88 * a),
            );
            if is_mdns_local {
                let fallback_alpha = (0.68 + 0.10 * f.day_w) * a;
                self.text.push_truncated(
                    "or 192.168.100.1",
                    276.0,
                    [QR_CENTER_X, 420.0],
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Center,
                    rgba(RGB_TEXT_HINT, fallback_alpha),
                );
            }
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
            "Set Up on iPhone",
            QR_RIGHT_X,
            124.0,
            FontWeight::Medium,
            FONT_HEADING,
            TextAlign::Left,
            rgba(RGB_WHITE, a),
        );

        // Step 1: Dynamic CarPlay-aware instruction
        self.text.push_text(
            "1.",
            QR_RIGHT_X,
            182.0,
            FontWeight::Medium,
            FONT_BODY,
            TextAlign::Left,
            rgba(RGB_ICE_CYAN, a),
        );
        let mut step2_y = 236.0;
        if f.carplay.live {
            self.text.push_truncated(
                "Keep iPhone on CarPlay Wi-Fi",
                QR_RIGHT_STEP_MAX_W,
                [QR_RIGHT_STEP_TEXT_X, 182.0],
                FontWeight::Regular,
                FONT_BODY,
                TextAlign::Left,
                rgba(RGB_TEXT_BODY, 0.94 * a),
            );
        } else {
            let has_wifi_suffix = ap_ssid.ends_with("Wi-Fi");
            self.str_buf.clear();
            if has_wifi_suffix {
                let _ = write!(self.str_buf, "Join {ap_ssid}");
            } else {
                let _ = write!(self.str_buf, "Join {ap_ssid} Wi-Fi");
            }
            let step1_w =
                self.text
                    .measure_width(self.str_buf.as_str(), FontWeight::Regular, FONT_BODY);
            if step1_w <= QR_RIGHT_STEP_MAX_W {
                self.text.push_text(
                    self.str_buf.as_str(),
                    QR_RIGHT_STEP_TEXT_X,
                    182.0,
                    FontWeight::Regular,
                    FONT_BODY,
                    TextAlign::Left,
                    rgba(RGB_TEXT_BODY, 0.94 * a),
                );
            } else {
                self.str_buf.clear();
                let _ = write!(self.str_buf, "Join {ap_ssid}");
                self.text.push_truncated(
                    self.str_buf.as_str(),
                    QR_RIGHT_STEP_MAX_W,
                    [QR_RIGHT_STEP_TEXT_X, 182.0],
                    FontWeight::Regular,
                    FONT_BODY,
                    TextAlign::Left,
                    rgba(RGB_TEXT_BODY, 0.94 * a),
                );
                self.text.push_text(
                    if has_wifi_suffix {
                        "on your iPhone"
                    } else {
                        "Wi-Fi on your iPhone"
                    },
                    QR_RIGHT_STEP_TEXT_X,
                    208.0,
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Left,
                    rgba(RGB_TEXT_BODY, 0.86 * a),
                );
                step2_y = 248.0;
            }
        }

        // Step 2: Scan QR code with Camera
        self.text.push_text(
            "2.",
            QR_RIGHT_X,
            step2_y,
            FontWeight::Medium,
            FONT_BODY,
            TextAlign::Left,
            rgba(RGB_ICE_CYAN, a),
        );
        self.text.push_text(
            "Scan QR code with Camera",
            QR_RIGHT_STEP_TEXT_X,
            step2_y,
            FontWeight::Regular,
            FONT_BODY,
            TextAlign::Left,
            rgba(RGB_TEXT_BODY, 0.94 * a),
        );

        // Live status row (`y = 306`)
        self.draw_dev_qr_status_row(dev, f, a);

        // Bottom focused unboxed action (`Cancel` or `Done` on Saved)
        let action_label = if qr.phase == DevQrPhase::Saved {
            "Done"
        } else {
            "Cancel"
        };
        self.ribbons.push_gaussian_aura(
            434.0,
            QR_ACTION_Y,
            72.0,
            24.0,
            rgba(RGB_FILAMENT_ICE, (0.14 * a * ctx.day_boost).min(1.0)),
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (434.0, QR_ACTION_Y + 28.0),
            span_radius: 62.0,
            taper_power: 1.4,
            half_w: 4.4,
            falloff_rate: 1.25,
            color: [0.94, 0.97, 1.0, (0.84 * a * ctx.day_boost).min(1.0)],
            steps: 24,
        });
        self.text.push_text(
            action_label,
            QR_RIGHT_X,
            QR_ACTION_Y,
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
        let status_y = QR_STATUS_Y;
        let disc_x = 390.0;
        let breath = 0.55 + 0.45 * (f.time_s * 3.8).sin();
        match qr.phase {
            DevQrPhase::Waiting | DevQrPhase::Inactive => {
                self.ribbons.push_radial_glow(
                    disc_x,
                    status_y,
                    13.0,
                    0.22,
                    rgba(RGB_MINT_GLOW, 0.34 * breath * a),
                );
                self.ribbons.push_disc(
                    disc_x,
                    status_y,
                    5.0,
                    rgba(RGB_MINT_GLOW, (0.72 + 0.28 * breath) * a),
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
            }
            DevQrPhase::PageOpened => {
                self.ribbons.push_radial_glow(
                    disc_x,
                    status_y,
                    13.0,
                    0.22,
                    rgba(RGB_ICE_CYAN, 0.34 * breath * a),
                );
                self.ribbons
                    .push_disc(disc_x, status_y, 5.2, rgba(RGB_ICE_CYAN, a));
                self.text.push_text(
                    "iPhone connected",
                    QR_RIGHT_STATUS_X,
                    status_y,
                    FontWeight::Medium,
                    FONT_BODY,
                    TextAlign::Left,
                    rgba(RGB_ICE_CYAN, a),
                );
            }
            DevQrPhase::Saved => {
                self.ribbons.push_radial_glow(
                    disc_x,
                    status_y,
                    14.0,
                    0.20,
                    rgba(RGB_MINT_CONNECTED, 0.42 * a),
                );
                self.ribbons
                    .push_disc(disc_x, status_y, 5.5, rgba(RGB_EMERALD_DOT, a));
                self.str_buf.clear();
                if dev.configured_ssid.is_empty() {
                    let _ = write!(self.str_buf, "Saved");
                } else {
                    let _ = write!(self.str_buf, "Saved · {}", dev.configured_ssid.as_str());
                }
                self.text.push_truncated(
                    self.str_buf.as_str(),
                    QR_RIGHT_STATUS_MAX_W,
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
                    QR_RIGHT_STATUS_MAX_W,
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
