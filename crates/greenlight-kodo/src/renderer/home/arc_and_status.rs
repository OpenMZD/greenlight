//! Home Layer A arc destinations and below-horizon live status lines.

use core::fmt::Write;

use super::{HomeChoreography, JUST_PAIRED_HINT_COPY};
use crate::layout::{HOME_DOWN_CHEVRON_Y, HORIZON_BREADCRUMB_CHEVRON_Y, HORIZON_BREADCRUMB_Y};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{StackStr, smoothstep};
use crate::renderer::{KodoRenderer, day_mix};
use crate::state::{
    AudioSource, CarPlayLinkStatus, DevLiveSshState, HOME_STOP_CARPLAY, HOME_STOP_FM,
    HOME_STOP_MAPS, HOME_STOP_VEHICLE, KodoEngine, KodoFrameState, MapGuidanceUiState,
    format_map_distance_imperial,
};
use crate::tokens::{
    FONT_HOME_HERO, FONT_MICRO, FONT_ROW_TITLE, FONT_SUBHEAD, RGB_AMBER_FOCUS, RGB_AMBER_WARM,
    RGB_ICE_CYAN, RGB_MINT_CONNECTED, RGB_MINT_GLOW, RGB_TEXT_HINT, RGB_WHITE, SCREEN_CENTER_X,
    STROKE_STANDARD, SUB_HORIZON_Y, rgba,
};

impl KodoRenderer {
    pub(super) fn draw_home_arc_destinations(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ch: &HomeChoreography,
        count: usize,
    ) {
        let inactive_floor = day_mix(0.60, 0.74, f.day_w);
        let items = engine.home_items();
        let fallback_names = ["CarPlay", "FM Radio", "Maps", "Vehicle", "Settings"];
        for i in 0..count {
            let delta = i as f32 - f.home_scroll;
            let abs_d = delta.abs();
            if abs_d > 2.2 {
                continue;
            }
            let arc_a = delta * 0.42;
            let x = SCREEN_CENTER_X + arc_a.sin() * 630.0;
            let focus_f = (1.0 - abs_d * 0.92).max(0.0);
            let smooth_f = focus_f * focus_f * (3.0 - 2.0 * focus_f);
            let label = if i == HOME_STOP_CARPLAY {
                "CarPlay"
            } else if i == HOME_STOP_FM && f.audio.source == AudioSource::Usb {
                "USB Audio"
            } else if i < items.len() {
                items[i].name
            } else {
                fallback_names[i.min(4)]
            };

            if i == HOME_STOP_CARPLAY && ch.dive > 0.005 {
                let y = 217.0 + (HORIZON_BREADCRUMB_Y - 217.0) * ch.dive_travel;
                let sz = (FONT_HOME_HERO + (FONT_MICRO - FONT_HOME_HERO) * ch.dive_e).round();
                let a = (1.0 + (0.72 - 1.0) * ch.dive_e)
                    * (0.28 + 0.72 * smooth_f)
                    * ch.plane_text_gate
                    * ch.stage3_hero;
                self.text.push_text(
                    label,
                    x,
                    y,
                    FontWeight::Medium,
                    sz,
                    TextAlign::Center,
                    rgba(RGB_WHITE, a),
                );
                // Upward chevron right above "CarPlay" breadcrumb strictly while Spatial Device
                // Horizon (Layer B) is visible; never pops in during Pairing open or smooth dismiss.
                let up_a = smoothstep(0.45, 1.0, ch.dive)
                    * (1.0 - smoothstep(0.0, 0.48, ch.pair_m))
                    * 0.66
                    * ch.text_alpha;
                if up_a > 0.01 {
                    self.ribbons.push_small_chevron_v(
                        (SCREEN_CENTER_X, HORIZON_BREADCRUMB_CHEVRON_Y),
                        (6.8, 3.2),
                        true,
                        STROKE_STANDARD,
                        [0.86, 0.91, 0.96, up_a],
                    );
                }
                continue;
            }

            let (item_a, item_wake_lift) = if i == f.home_idx {
                (ch.hero_a, ch.hero_wake_lift)
            } else {
                (ch.flank_a, ch.flank_wake_lift)
            };
            if item_a <= 0.01 {
                continue;
            }
            let y = 217.0 + delta * delta * 18.0 + item_wake_lift - ch.dive_travel * 68.0;
            let z_sc = 1.0 - abs_d.min(1.6) * 0.08;
            let sx = z_sc * arc_a.cos().max(0.62);
            let sy = z_sc;
            let font_size = (FONT_ROW_TITLE + smooth_f * (FONT_HOME_HERO - FONT_ROW_TITLE)).round();
            let stop_fade = 1.0 - smoothstep(1.04, 1.36, abs_d);
            let bezel_fade = smoothstep(56.0, 136.0, x) * smoothstep(744.0, 664.0, x);
            // Yield right-flanking Home stops cleanly behind Volume HUD's 56px icon & 20px crescent
            let vol_yield =
                1.0 - smoothstep(515.0, 620.0, x) * f.volume.alpha.clamp(0.0, 1.0) * 0.96;
            let edge_fade = stop_fade * bezel_fade * vol_yield;
            let op = ((inactive_floor + smooth_f * (1.0 - inactive_floor)) * edge_fade).max(0.0)
                * item_a;
            let weight = if smooth_f > 0.5 {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            };
            self.text.push_text_scaled(
                label,
                [x, y],
                weight,
                font_size,
                TextAlign::Center,
                [1.0, 1.0, 1.0, op],
                [sx, sy],
            );
        }
    }

    pub(super) fn draw_home_below_horizon_status(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ch: &HomeChoreography,
    ) {
        let settle_frac = (f.home_scroll - f.home_idx as f32).abs();
        let home_sub_a = (1.0 - settle_frac * 1.6).max(0.15)
            * (1.0 - smoothstep(0.0, 0.45, ch.dive))
            * ch.text_alpha;
        if home_sub_a <= 0.01 {
            return;
        }
        let sub_lift = ch.sub_wake_lift - ch.dive_travel * 46.0;
        match f.home_idx {
            HOME_STOP_CARPLAY => self.draw_home_carplay_status(engine, f, home_sub_a, sub_lift),
            HOME_STOP_FM => self.draw_home_audio_status(engine, f, home_sub_a, sub_lift),
            HOME_STOP_MAPS
                if f.map.pack_loaded && f.map.guidance_state == MapGuidanceUiState::Navigating =>
            {
                self.draw_home_maps_status(f, home_sub_a, sub_lift);
            }
            HOME_STOP_VEHICLE => self.draw_home_vehicle_status(f, home_sub_a, sub_lift),
            _ => {
                // Settings stop and idle Maps keep the horizon serene with no live status line.
            }
        }
    }

    fn draw_home_carplay_status(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        home_sub_a: f32,
        sub_lift: f32,
    ) {
        let devices = engine.paired_devices();
        let dev = engine.dev_state();
        let live_ssh_holding_wifi =
            dev.live_ssh_state == DevLiveSshState::Active && !f.carplay.live;
        let mut ssh_hint = StackStr::<48>::new();
        if live_ssh_holding_wifi {
            if dev.live_ssh_ip.is_empty() {
                let _ = write!(ssh_hint, "Home Wi-Fi · SSH Active");
            } else {
                let _ = write!(ssh_hint, "Home Wi-Fi · {}", dev.live_ssh_ip.as_str());
            }
        }

        if f.carplay.status == CarPlayLinkStatus::Fault {
            let main_str = "CarPlay Unavailable";
            let cause = if f.carplay.fault_reason.is_empty() {
                "Wi-Fi / MFi Fault"
            } else {
                f.carplay.fault_reason.as_str()
            };
            let main_w = self
                .text
                .measure_width(main_str, FontWeight::Medium, FONT_ROW_TITLE);
            let start_x = SCREEN_CENTER_X - (26.0 + main_w) * 0.5;
            self.ribbons.push_disc(
                start_x + 8.0,
                322.0 + sub_lift,
                5.8,
                rgba(RGB_AMBER_FOCUS, home_sub_a),
            );
            self.text.push_text(
                main_str,
                start_x + 26.0,
                322.0 + sub_lift,
                FontWeight::Medium,
                FONT_ROW_TITLE,
                TextAlign::Left,
                rgba(RGB_WHITE, home_sub_a),
            );
            self.text.push_truncated(
                cause,
                700.0,
                [SCREEN_CENTER_X, 356.0 + sub_lift],
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Center,
                rgba(RGB_AMBER_WARM, 0.94 * home_sub_a),
            );
        } else if devices.is_empty() {
            // 0 phones paired: calm sapphire-ice "Pair Phone" (plus live Home Wi-Fi SSH IP hint when wlan0 is held)
            self.text.push_text(
                "Pair Phone",
                SCREEN_CENTER_X,
                if live_ssh_holding_wifi {
                    322.0 + sub_lift
                } else {
                    SUB_HORIZON_Y + sub_lift
                },
                FontWeight::Medium,
                FONT_SUBHEAD,
                TextAlign::Center,
                rgba(RGB_ICE_CYAN, home_sub_a),
            );
            if live_ssh_holding_wifi {
                self.text.push_truncated(
                    ssh_hint.as_str(),
                    700.0,
                    [SCREEN_CENTER_X, 356.0 + sub_lift],
                    FontWeight::Medium,
                    FONT_MICRO,
                    TextAlign::Center,
                    rgba(RGB_MINT_CONNECTED, home_sub_a),
                );
            }
        } else if let Some(p_idx) = engine.primary_display_device_index()
            && let Some(p_dev) = devices.get(p_idx)
        {
            self.text.push_truncated(
                p_dev.name.as_str(),
                700.0,
                [SCREEN_CENTER_X, 320.0 + sub_lift],
                FontWeight::Medium,
                FONT_ROW_TITLE,
                TextAlign::Center,
                rgba(RGB_WHITE, 0.94 * home_sub_a),
            );
            let is_cp_connected = engine.is_device_carplay_connected(p_idx) || f.carplay.live;
            let is_cp_connecting = !is_cp_connected
                && (engine.is_device_carplay_connecting(p_idx)
                    || f.carplay.status == CarPlayLinkStatus::Connecting);
            let (st_txt, st_w, st_col) = if is_cp_connected {
                (
                    "Connected",
                    FontWeight::Medium,
                    rgba(RGB_MINT_CONNECTED, home_sub_a),
                )
            } else if live_ssh_holding_wifi {
                (
                    ssh_hint.as_str(),
                    FontWeight::Medium,
                    rgba(RGB_MINT_CONNECTED, home_sub_a),
                )
            } else if is_cp_connecting {
                (
                    "Starting CarPlay…",
                    FontWeight::Medium,
                    rgba(RGB_MINT_GLOW, home_sub_a),
                )
            } else {
                (
                    "Paired",
                    FontWeight::Regular,
                    [
                        0.660,
                        0.720,
                        0.800,
                        day_mix(0.88, 0.98, f.day_w) * home_sub_a,
                    ],
                )
            };
            self.text.push_truncated(
                st_txt,
                700.0,
                [SCREEN_CENTER_X, 354.0 + sub_lift],
                st_w,
                FONT_MICRO,
                TextAlign::Center,
                st_col,
            );
            let show_just_paired_hint =
                !live_ssh_holding_wifi && is_cp_connecting && f.pairing.just_paired_hint;
            if show_just_paired_hint {
                self.text.push_text(
                    JUST_PAIRED_HINT_COPY,
                    SCREEN_CENTER_X,
                    384.0 + sub_lift,
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Center,
                    rgba(RGB_TEXT_HINT, 0.86 * home_sub_a),
                );
            } else if f.pairing.can_down_bump_devices {
                let bob = (f.time_s * 2.2).sin() * 1.4;
                self.ribbons.push_small_chevron_v(
                    (SCREEN_CENTER_X, HOME_DOWN_CHEVRON_Y + bob + sub_lift),
                    (9.0, 3.8),
                    false,
                    2.2,
                    [0.86, 0.91, 0.96, 0.62 * home_sub_a],
                );
            }
        }
    }

    fn draw_home_audio_status(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        home_sub_a: f32,
        sub_lift: f32,
    ) {
        let mut main_str = StackStr::<96>::new();
        let mut sub_str = StackStr::<96>::new();
        if f.audio.source == AudioSource::Usb {
            let tracks = engine.usb_tracks();
            if let Some(trk) = tracks.get(f.audio.usb_idx) {
                if trk.artist.is_empty() {
                    let _ = write!(main_str, "{}", trk.title.as_str());
                } else {
                    let _ = write!(main_str, "{} — {}", trk.artist.as_str(), trk.title.as_str());
                }
                let _ = write!(
                    sub_str,
                    "{} · {}",
                    if trk.fmt.is_empty() {
                        "USB AUDIO"
                    } else {
                        trk.fmt.as_str()
                    },
                    if f.audio.usb_playing {
                        "Playing"
                    } else {
                        "Paused"
                    }
                );
            }
        } else {
            let live_rds = engine.live_rds().filter(|r| {
                ((r.freq_khz as f32 / 1000.0) - f.audio.tuned_freq).abs() < 0.06
                    && (!r.ps.as_str().is_empty() || !r.rt.as_str().is_empty())
            });
            if let Some(rds) = live_rds {
                let ps = if rds.ps.as_str().is_empty() {
                    if rds.stereo { "FM STEREO" } else { "FM" }
                } else {
                    rds.ps.as_str()
                };
                let _ = write!(main_str, "{:.1} · {ps}", f.audio.tuned_freq);
                if !rds.rt.as_str().is_empty() {
                    let rt_short = rds
                        .rt
                        .as_str()
                        .split('·')
                        .next()
                        .unwrap_or(rds.rt.as_str())
                        .trim();
                    let _ = write!(sub_str, "{rt_short}");
                } else if !rds.pty.as_str().is_empty() {
                    let _ = write!(sub_str, "{}", rds.pty.as_str());
                }
            } else {
                let _ = write!(main_str, "{:.1} MHz", f.audio.tuned_freq);
            }
        }
        if !main_str.as_str().is_empty() {
            self.text.push_truncated(
                main_str.as_str(),
                700.0,
                [400.0, 326.0 + sub_lift],
                FontWeight::Medium,
                28.0,
                TextAlign::Center,
                [1.0, 1.0, 1.0, home_sub_a],
            );
        }
        if !sub_str.as_str().is_empty() {
            self.text.push_truncated(
                sub_str.as_str(),
                700.0,
                [400.0, 362.0 + sub_lift],
                FontWeight::Regular,
                22.0,
                TextAlign::Center,
                [
                    0.835,
                    0.871,
                    0.914,
                    day_mix(0.82, 0.94, f.day_w) * home_sub_a,
                ],
            );
        }
    }

    fn draw_home_maps_status(&mut self, f: &KodoFrameState, home_sub_a: f32, sub_lift: f32) {
        let mut main_str = StackStr::<96>::new();
        let mut sub_str = StackStr::<96>::new();
        let dist = format_map_distance_imperial(f.map.distance_to_maneuver_m);
        if !f.map.road_name.is_empty() {
            let _ = write!(main_str, "{} · {}", dist.as_str(), f.map.road_name.as_str());
        } else {
            let _ = write!(main_str, "Next Turn · {}", dist.as_str());
        }
        let eta_min = ((f.map.eta_seconds + 30) / 60).max(1);
        let rem = format_map_distance_imperial(f.map.remaining_distance_m);
        let _ = write!(sub_str, "{eta_min} min · {}", rem.as_str());
        self.text.push_truncated(
            main_str.as_str(),
            700.0,
            [400.0, 326.0 + sub_lift],
            FontWeight::Medium,
            28.0,
            TextAlign::Center,
            [1.0, 1.0, 1.0, home_sub_a],
        );
        self.text.push_truncated(
            sub_str.as_str(),
            700.0,
            [400.0, 362.0 + sub_lift],
            FontWeight::Regular,
            22.0,
            TextAlign::Center,
            [
                0.835,
                0.871,
                0.914,
                day_mix(0.82, 0.94, f.day_w) * home_sub_a,
            ],
        );
    }

    fn draw_home_vehicle_status(&mut self, f: &KodoFrameState, home_sub_a: f32, sub_lift: f32) {
        let mut main_str = StackStr::<96>::new();
        let avg = f.vehicle.tel.cluster_avg_in_unit(f.vehicle.fuel_unit);
        let cap_pct = if f.vehicle.ieloop_equipped {
            f.vehicle
                .tel
                .stability
                .display_cap_pct()
                .or_else(|| f.vehicle.tel.cap_soc_pct())
        } else {
            None
        };
        let unit = f.vehicle.fuel_unit.label();
        match (avg, cap_pct) {
            (Some(a), Some(c)) => {
                let _ = write!(main_str, "{a:.1} {unit}  ·  i-ELOOP {c}%");
            }
            (Some(a), None) => {
                let _ = write!(main_str, "{a:.1} {unit}");
            }
            (None, Some(c)) => {
                let _ = write!(main_str, "i-ELOOP  {c}%");
            }
            (None, None) => {
                // Keep horizon serene until live vehicle telemetry arrives.
            }
        }
        if !main_str.as_str().is_empty() {
            self.text.push_truncated(
                main_str.as_str(),
                700.0,
                [SCREEN_CENTER_X, 326.0 + sub_lift],
                FontWeight::Medium,
                26.0,
                TextAlign::Center,
                [1.0, 1.0, 1.0, home_sub_a],
            );
        }
    }
}
