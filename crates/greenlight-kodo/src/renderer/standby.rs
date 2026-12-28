//! PASS 7b: CarPlay Standby & First-Time Pairing 3D plane (Z=2).

use core::fmt::Write;

use super::{KodoRenderer, day_mix};
use crate::layout::{PAIRING_CTA_RETRY_Y, PAIRING_CTA_STOP_Y, STANDBY_RIDGE_Y};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{BeamSpec, EmblemStyle, smoothstep};
use crate::state::{
    CarPlayLinkStatus, KodoEngine, KodoFrameState, PAIRING_WINDOW_SECS, STANDBY_ROW_PITCH,
    STANDBY_ROW_TOP, StandbyMode,
};
use crate::tokens::{
    FONT_ACTION, FONT_BODY_LG, FONT_HERO_PAIR, FONT_MICRO, FONT_SUBHEAD, HINGE_HOME_Y,
    RGB_ICE_CYAN, RGB_MINT_GLOW, RGB_TEXT_BODY, RGB_TEXT_HINT, RGB_TEXT_SUB, RGB_WHITE,
    SCREEN_CENTER_X, STROKE_HAIRLINE, rgba,
};

impl KodoRenderer {
    /// PASS 7b: CarPlay Standby & First-Time Pairing 3D Plane (Z=2).
    /// Same 18 deg / 240 ms horizon unfold as FM & Settings; zero-box obsidian architecture.
    pub(super) fn draw_carplay_standby_plane(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        standby_vis: f32,
        ui_vis: f32,
        day_boost: f32,
    ) {
        let mvp = f.pose_standby.to_mvp_800x480();
        let alpha = ui_vis * smoothstep(0.50, 0.90, f.standby_w);

        self.ribbons.clear();
        self.text.clear();

        match f.pairing.standby_mode {
            StandbyMode::Pairing => self.draw_standby_pairing(f, standby_vis, alpha, day_boost),
            StandbyMode::DeviceList => {
                self.draw_standby_device_list(engine, f, standby_vis, alpha, day_boost);
            }
            StandbyMode::Fault => self.draw_standby_fault(f, standby_vis, alpha, day_boost),
        }

        self.flush_ribbons(&mvp, false);
        self.flush_text(&mvp, false);
    }

    fn draw_standby_pairing(
        &mut self,
        f: &KodoFrameState,
        standby_vis: f32,
        alpha: f32,
        day_boost: f32,
    ) {
        // Mode 1: 120 s timed Bluetooth discoverability (Bluetooth rune in sapphire ice)
        let em_rgb = if f.pairing.session.is_active() {
            RGB_ICE_CYAN
        } else {
            [0.745, 0.800, 0.870]
        };
        self.ribbons.push_bt_pairing_emblem(EmblemStyle {
            center: (SCREEN_CENTER_X, 142.0),
            scale: 1.18,
            t_sec: f.time_s,
            active: f.pairing.session.is_active(),
            rgb: em_rgb,
            alpha: standby_vis * day_boost,
        });
        self.text.push_text(
            "Pair Phone",
            SCREEN_CENTER_X,
            214.0,
            FontWeight::Medium,
            FONT_HERO_PAIR,
            TextAlign::Center,
            rgba(RGB_WHITE, alpha),
        );

        // Curved Horizon Line (y=266) with draining 120 s sapphire-ice progress whisper
        let frac = if f.pairing.session.is_active() {
            (f.pairing.session.remaining_s() / PAIRING_WINDOW_SECS).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.ribbons.push_tinted_curved_horizon(
            HINGE_HOME_Y,
            19.0,
            RGB_ICE_CYAN,
            Some(frac),
            standby_vis,
            day_boost,
        );

        // Instructions below horizon (hidden when pairing timed out -> <= 3 lines total)
        if !f.pairing.session.is_expired() {
            self.text.push_text(
                "On phone: Settings  ›  Bluetooth",
                SCREEN_CENTER_X,
                314.0,
                FontWeight::Regular,
                FONT_BODY_LG,
                TextAlign::Center,
                rgba(RGB_TEXT_BODY, day_mix(0.92, 0.98, f.day_w) * alpha),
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
                [SCREEN_CENTER_X, 352.0],
                FontWeight::Medium,
                FONT_BODY_LG,
                TextAlign::Center,
                rgba(RGB_ICE_CYAN, day_mix(0.92, 1.0, f.day_w) * alpha),
            );
        }

        // Bottom open-space action (zero box, tapered underline, optically centered on x=400)
        if f.pairing.session.is_active() {
            let rem = crate::state::format_mm_ss(f.pairing.session.remaining_s().ceil());
            self.text.push_text(
                rem.as_str(),
                370.0,
                PAIRING_CTA_STOP_Y,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Right,
                rgba(RGB_TEXT_HINT, day_mix(0.86, 0.96, f.day_w) * alpha),
            );
            self.text.push_text(
                "·",
                388.0,
                PAIRING_CTA_STOP_Y,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Center,
                rgba(RGB_TEXT_HINT, 0.72 * alpha),
            );
            self.text.push_text(
                "Stop",
                440.0,
                PAIRING_CTA_STOP_Y,
                FontWeight::Medium,
                FONT_ACTION,
                TextAlign::Center,
                rgba(RGB_WHITE, alpha),
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (440.0, PAIRING_CTA_STOP_Y + 22.0),
                span_radius: 44.0,
                taper_power: STROKE_HAIRLINE,
                half_w: 4.2,
                falloff_rate: 1.25,
                color: [0.94, 0.97, 1.0, 0.82 * standby_vis * day_boost],
                steps: 24,
            });
        } else if f.pairing.session.is_expired() {
            self.text.push_text(
                "Pairing timed out",
                SCREEN_CENTER_X,
                330.0,
                FontWeight::Regular,
                FONT_BODY_LG,
                TextAlign::Center,
                rgba(RGB_TEXT_SUB, 0.88 * alpha),
            );
            self.text.push_text(
                "Pair Again",
                SCREEN_CENTER_X,
                PAIRING_CTA_RETRY_Y,
                FontWeight::Medium,
                FONT_SUBHEAD,
                TextAlign::Center,
                rgba(RGB_MINT_GLOW, alpha),
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (SCREEN_CENTER_X, PAIRING_CTA_RETRY_Y + 22.0),
                span_radius: 78.0,
                taper_power: STROKE_HAIRLINE,
                half_w: 4.4,
                falloff_rate: 1.25,
                color: [0.525, 0.937, 0.760, 0.80 * standby_vis * day_boost],
                steps: 24,
            });
        }
    }

    fn draw_standby_device_list(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        standby_vis: f32,
        alpha: f32,
        day_boost: f32,
    ) {
        let devices = engine.paired_devices();
        let connected_dev = devices
            .iter()
            .enumerate()
            .find(|(i, _)| engine.is_device_carplay_connected(*i))
            .map(|(_, d)| d);
        let connecting_dev = devices
            .iter()
            .enumerate()
            .find(|(i, _)| engine.is_device_carplay_connecting(*i))
            .map(|(_, d)| d);
        self.ribbons.push_pairing_emblem(EmblemStyle {
            center: (400.0, 104.0),
            scale: 0.92,
            t_sec: f.time_s,
            active: connecting_dev.is_some()
                || (!f.carplay.live && f.carplay.status == CarPlayLinkStatus::Connecting),
            rgb: [0.655, 0.953, 0.816],
            alpha: 0.88 * standby_vis * day_boost,
        });
        self.str_buf.clear();
        if let Some(conn) = connected_dev {
            let _ = write!(self.str_buf, "Connected · {}", conn.name.as_str());
        } else if let Some(dev) = connecting_dev {
            let _ = write!(self.str_buf, "Connecting to {}…", dev.name.as_str());
        } else if !f.carplay.live
            && f.carplay.status == CarPlayLinkStatus::Connecting
            && !f.carplay.device_name.is_empty()
        {
            let _ = write!(
                self.str_buf,
                "Connecting to {}…",
                f.carplay.device_name.as_str()
            );
        } else {
            let _ = write!(self.str_buf, "CarPlay Standby");
        }
        self.text.push_truncated(
            self.str_buf.as_str(),
            700.0,
            [400.0, 148.0],
            FontWeight::Medium,
            27.0,
            TextAlign::Center,
            [1.0, 1.0, 1.0, alpha],
        );

        // Curved Horizon Ridge at y=178
        self.ribbons.push_tinted_curved_horizon(
            STANDBY_RIDGE_Y,
            8.0,
            [0.92, 0.96, 1.0],
            None,
            standby_vis,
            day_boost,
        );

        // Focus beam + soft aura smoothly tracking f.pairing.standby_row_y
        let total_rows = devices.len() + 1;
        let max_visible = 4usize;
        let scroll_top = f.pairing.standby_row_idx.saturating_sub(max_visible - 1);
        let scroll_px = (scroll_top as f32) * STANDBY_ROW_PITCH;
        let foc_y = f.pairing.standby_row_y - scroll_px;
        self.ribbons.push_gaussian_aura(
            400.0,
            foc_y,
            190.0,
            22.0,
            [0.45, 0.72, 0.62, 0.14 * standby_vis * day_boost],
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (400.0, foc_y + 28.0),
            span_radius: 332.0,
            taper_power: 1.35,
            half_w: 4.6,
            falloff_rate: 1.25,
            color: [0.94, 0.97, 1.0, 0.62 * standby_vis * day_boost],
            steps: 44,
        });

        let visible_end = (scroll_top + max_visible).min(total_rows);
        for i in scroll_top..visible_end {
            let y = STANDBY_ROW_TOP + ((i - scroll_top) as f32) * STANDBY_ROW_PITCH;
            if i + 1 < visible_end {
                self.ribbons.push_tapered_h_beam(BeamSpec {
                    center: (400.0, y + STANDBY_ROW_PITCH * 0.5),
                    span_radius: 326.0,
                    taper_power: 1.55,
                    half_w: 3.0,
                    falloff_rate: 1.45,
                    color: [0.88, 0.93, 1.0, 0.06 * standby_vis * day_boost],
                    steps: 32,
                });
            }
            self.draw_standby_device_row(engine, f, i, y, standby_vis, alpha, day_boost);
        }
    }

    fn draw_standby_device_row(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        idx: usize,
        y: f32,
        standby_vis: f32,
        alpha: f32,
        day_boost: f32,
    ) {
        let is_foc = idx == f.pairing.standby_row_idx;
        let (lw, lsz, lcol) = if is_foc {
            (FontWeight::Medium, 29.0, [1.0, 1.0, 1.0, alpha])
        } else {
            (
                FontWeight::Regular,
                25.0,
                [0.910, 0.941, 0.973, day_mix(0.84, 0.94, f.day_w) * alpha],
            )
        };
        if let Some(dev) = engine.paired_devices().get(idx) {
            let is_cp_connected = engine.is_device_carplay_connected(idx);
            let is_cp_connecting = engine.is_device_carplay_connecting(idx);
            let name_max_w = if is_cp_connecting { 390.0 } else { 470.0 };
            self.text.push_truncated(
                dev.name.as_str(),
                name_max_w,
                [64.0, y],
                lw,
                lsz,
                TextAlign::Left,
                lcol,
            );
            if is_cp_connecting {
                self.text.push_text(
                    "Connecting…",
                    626.0,
                    y,
                    FontWeight::Medium,
                    22.0,
                    TextAlign::Right,
                    [0.655, 0.953, 0.816, alpha],
                );
                self.ribbons.push_segment(
                    (644.0, y - 10.0),
                    (644.0, y + 10.0),
                    1.4,
                    [1.0, 1.0, 1.0, 0.28 * alpha],
                    false,
                );
                let cancel_a = if is_foc {
                    alpha
                } else {
                    day_mix(0.86, 0.95, f.day_w) * alpha
                };
                self.text.push_text(
                    "Cancel",
                    736.0,
                    y,
                    FontWeight::Medium,
                    23.0,
                    TextAlign::Right,
                    [1.0, 1.0, 1.0, cancel_a],
                );
                if is_foc {
                    self.ribbons.push_tapered_h_beam(BeamSpec {
                        center: (700.0, y + 24.0),
                        span_radius: 34.0,
                        taper_power: 1.4,
                        half_w: 3.8,
                        falloff_rate: 1.25,
                        color: [0.95, 0.98, 1.0, 0.78 * standby_vis * day_boost],
                        steps: 16,
                    });
                }
            } else if is_cp_connected {
                self.text.push_text(
                    "Connected  ›",
                    736.0,
                    y,
                    FontWeight::Medium,
                    24.0,
                    TextAlign::Right,
                    [0.525, 0.937, 0.675, alpha],
                );
            } else {
                let chev_col = if is_foc {
                    [1.0, 1.0, 1.0, alpha]
                } else {
                    [0.835, 0.875, 0.922, day_mix(0.80, 0.90, f.day_w) * alpha]
                };
                self.text.push_text(
                    "›",
                    736.0,
                    y,
                    FontWeight::Medium,
                    28.0,
                    TextAlign::Right,
                    chev_col,
                );
            }
        } else {
            let pair_col = if is_foc {
                [0.655, 0.953, 0.816, alpha]
            } else {
                [0.820, 0.920, 0.880, day_mix(0.84, 0.94, f.day_w) * alpha]
            };
            self.text.push_text(
                "Pair New Phone",
                64.0,
                y,
                lw,
                lsz,
                TextAlign::Left,
                pair_col,
            );
            self.text.push_text(
                "›",
                736.0,
                y,
                FontWeight::Medium,
                28.0,
                TextAlign::Right,
                pair_col,
            );
        }
    }

    fn draw_standby_fault(
        &mut self,
        f: &KodoFrameState,
        standby_vis: f32,
        alpha: f32,
        day_boost: f32,
    ) {
        // Mode 3: Calm Amber Hardware / Wi-Fi / MFi Fault
        self.ribbons.push_radial_glow(
            400.0,
            134.0,
            36.0,
            0.10,
            [0.961, 0.620, 0.043, 0.24 * standby_vis * day_boost],
        );
        self.ribbons
            .push_disc(400.0, 134.0, 7.2, [0.961, 0.620, 0.043, alpha]);
        self.text.push_text(
            "CarPlay Unavailable",
            400.0,
            186.0,
            FontWeight::Medium,
            38.0,
            TextAlign::Center,
            [1.0, 1.0, 1.0, alpha],
        );
        self.ribbons.push_tinted_curved_horizon(
            266.0,
            19.0,
            [0.980, 0.800, 0.440],
            None,
            standby_vis,
            day_boost,
        );
        let cause = if f.carplay.fault_reason.is_empty() {
            "Wi-Fi / MFi Fault"
        } else {
            f.carplay.fault_reason.as_str()
        };
        self.text.push_truncated(
            cause,
            700.0,
            [400.0, 306.0],
            FontWeight::Regular,
            24.0,
            TextAlign::Center,
            [0.835, 0.871, 0.914, alpha],
        );
        self.text.push_text(
            "Retry CarPlay",
            400.0,
            378.0,
            FontWeight::Medium,
            29.0,
            TextAlign::Center,
            [0.992, 0.902, 0.541, alpha],
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (400.0, 406.0),
            span_radius: 96.0,
            taper_power: 1.4,
            half_w: 4.4,
            falloff_rate: 1.25,
            color: [0.992, 0.840, 0.480, 0.78 * standby_vis * day_boost],
            steps: 28,
        });
    }
}
