//! PASS 8: Unified Top Bar (clock, CarPlay link status, active call timer, sub-screen headers).

use core::fmt::Write;

use crate::layout::{
    FM_TAB_TEXT_X, HOME_STATUS_DOT_X, HOME_WIFI_X, SUB_STATUS_DOT_OFFSET_X, SUB_WIFI_MAX_X,
    USB_TAB_TEXT_X, VEHICLE_TAB_BEAM_Y, VEHICLE_TAB_Y, vehicle_tab_x_for,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{BeamSpec, smoothstep};
use crate::renderer::telltales::warning_severity_palette;
use crate::renderer::{KodoRenderer, ORTHO_800X480, day_mix, format_mm_ss};
use crate::state::{
    AudioSource, CarPlayLinkStatus, KodoEngine, KodoFrameState, NavRoute, VehicleSettingsGroup,
    VehicleTab, VehicleZone, ease_out_cubic_01,
};
use crate::tokens::{
    FONT_ACTION, FONT_BODY_LG, FONT_CAPTION, FONT_MICRO, RADIUS_STATUS_DOT, RADIUS_SUB_STATUS_DOT,
    RGB_AMBER_FOCUS, RGB_DOT_OFFLINE, RGB_EMERALD_DOT, RGB_MINT_GLOW, RGB_TOPBAR_META, RGB_WHITE,
    RGB_WIFI_OFFLINE, RGB_WIFI_ONLINE, SCREEN_CENTER_X, TOP_BAR_RIGHT_X, TOP_BAR_Y, rgba,
};

impl KodoRenderer {
    pub(in crate::renderer) fn draw_top_bar(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        wake_text: f32,
    ) {
        let vis = wake_text * (1.0 - f.carplay.w);
        if vis < 0.02 {
            return;
        }
        let hw = f.screen_w[0].clamp(0.0, 1.0);
        let sw = f.screen_w[1].clamp(0.0, 1.0);
        let fw = f.screen_w[2].clamp(0.0, 1.0);
        let mw = f.maps_w.clamp(0.0, 1.0);
        let vw = f.vehicle_w.clamp(0.0, 1.0);
        let stw = f.standby_w.clamp(0.0, 1.0);
        let sub_w = (sw + fw + mw + vw + stw).min(1.0);
        let sub_non_standby_w = (sw + fw + mw + vw).min(1.0);

        self.ribbons.clear();
        self.text.clear();

        // 1. Rock-steady top-right clock (omitted when system clock has not synced)
        let clock_rendered_w = self.draw_top_bar_clock(f, hw, vis);

        // 2. Home top-bar elements (CarPlay dot + Wi-Fi + local date/ambient temperature)
        let home_top_a = hw * (1.0 - smoothstep(0.0, 0.55, f.pairing.dive_s));
        if home_top_a > 0.02 {
            self.draw_top_bar_home_status(f, clock_rendered_w, vis * home_top_a);
        }

        // 3. Sub-screen unified top-left `<` chevron
        if sub_w > 0.02 {
            let a = vis * sub_w;
            self.ribbons
                .push_back_chevron(rgba(RGB_WHITE, day_mix(0.88, 0.96, f.day_w) * a));
        }

        // 3b. Top-right CarPlay dot/Wi-Fi + optional active call timer (non-standby sub-screens)
        let sub_wifi_x = if f.clock.valid {
            (TOP_BAR_RIGHT_X - clock_rendered_w - 20.0).min(SUB_WIFI_MAX_X)
        } else {
            TOP_BAR_RIGHT_X - 11.0
        };
        let sub_dot_x = sub_wifi_x - SUB_STATUS_DOT_OFFSET_X;
        if sub_non_standby_w > 0.02 {
            self.draw_top_bar_subscreen_status(
                f,
                sub_dot_x,
                sub_wifi_x,
                vw,
                vis * sub_non_standby_w,
            );
        }

        // 3c. Single flush-left `< <Title>` header for drilled-in Settings sub-pages
        let settings_subpage_title = |route: NavRoute| -> Option<&'static str> {
            match route {
                NavRoute::SettingsGroup(raw) => {
                    VehicleSettingsGroup::from_u8(raw).map(|g| g.title())
                }
                NavRoute::SettingsWifi => Some("Wi-Fi & Updates"),
                NavRoute::SettingsCarPlayWifi => Some("CarPlay Wi-Fi"),
                NavRoute::SettingsDeveloper => Some("Developer Options"),
                NavRoute::SettingsDevWifiQr => Some("Internet Wi-Fi Setup"),
                _ => None,
            }
        };
        if sw > 0.02 {
            let sub_a = smoothstep(0.36, 0.85, f.subpage_w.clamp(0.0, 1.0));
            let title_spec = if let Some(title) = settings_subpage_title(f.nav_route) {
                let e = ease_out_cubic_01(f.set_sub_u.clamp(0.0, 1.0));
                let rem = if f.set_sub_dir != 0 { 1.0 - e } else { 0.0 };
                let x = FM_TAB_TEXT_X + f32::from(f.set_sub_dir) * 14.0 * rem;
                let mut a = vis * sw * sub_a;
                if f.set_sub_dir != 0 && f.set_sub_same_level {
                    a *= smoothstep(0.0, 0.65, e);
                }
                Some((title, x, a))
            } else if let Some(exit_route) = f.set_sub_exiting_route
                && let Some(title) = settings_subpage_title(exit_route)
            {
                let e = if f.set_sub_dir != 0 {
                    ease_out_cubic_01(f.set_sub_u.clamp(0.0, 1.0))
                } else {
                    1.0 - f.subpage_w.clamp(0.0, 1.0)
                };
                Some((title, FM_TAB_TEXT_X + 14.0 * e, vis * sw * sub_a))
            } else {
                None
            };
            if let Some((title, title_x, a)) = title_spec
                && a > 0.015
            {
                let max_w = if f.volume.active_call_secs.is_some() {
                    246.0
                } else {
                    (sub_dot_x - FM_TAB_TEXT_X - 20.0).max(240.0)
                };
                self.text.push_truncated(
                    title,
                    max_w,
                    [title_x, TOP_BAR_Y],
                    FontWeight::Medium,
                    FONT_BODY_LG,
                    TextAlign::Left,
                    rgba(RGB_WHITE, a),
                );
            }
        }

        // 4. FM / USB source switch header
        if fw > 0.02 {
            self.draw_top_bar_audio_header(engine, f, sub_dot_x, vis * fw);
        }

        // 5. Vehicle App single-row top-bar tabs or Warnings List / Detail sub-header
        if vw > 0.02 {
            self.draw_top_bar_vehicle_header(f, sub_dot_x, vis * vw);
        }

        self.flush_ribbons(&ORTHO_800X480, false);
        self.flush_text(&ORTHO_800X480, false);
    }

    fn draw_top_bar_clock(&mut self, f: &KodoFrameState, hw: f32, vis: f32) -> f32 {
        if !f.clock.valid {
            return 0.0;
        }
        self.str_buf.clear();
        if f.clock.is_24h {
            let _ = write!(self.str_buf, "{:02}:{:02}", f.clock.hour_24, f.clock.min);
        } else {
            let hr12 = match f.clock.hour_24 % 12 {
                0 => 12,
                h => h,
            };
            let _ = write!(self.str_buf, "{}:{:02}", hr12, f.clock.min);
        }
        let dive_trim = f.pairing.dive_s.clamp(0.0, 1.0) * 2.0 * hw;
        let clk_size = (FONT_ACTION + hw * 4.0 - dive_trim).round();
        let clock_rendered_w =
            self.text
                .measure_width(self.str_buf.as_str(), FontWeight::Medium, clk_size);
        self.text.push_text(
            self.str_buf.as_str(),
            TOP_BAR_RIGHT_X,
            TOP_BAR_Y,
            FontWeight::Medium,
            clk_size,
            TextAlign::Right,
            rgba(RGB_WHITE, (0.95 + hw * 0.05) * vis),
        );
        clock_rendered_w
    }

    fn draw_top_bar_home_status(&mut self, f: &KodoFrameState, clock_rendered_w: f32, a: f32) {
        let breath = 0.5 + 0.5 * (f.time_s * 1.8).sin();
        if f.carplay.live {
            self.ribbons.push_disc(
                HOME_STATUS_DOT_X,
                TOP_BAR_Y,
                11.0 + 1.7 * breath,
                rgba(RGB_EMERALD_DOT, (0.16 + 0.14 * breath) * a),
            );
            self.ribbons.push_disc(
                HOME_STATUS_DOT_X,
                TOP_BAR_Y,
                RADIUS_STATUS_DOT,
                rgba(RGB_EMERALD_DOT, a),
            );
        } else if f.carplay.status == CarPlayLinkStatus::Connecting {
            // Gentle breathing mint whisper while awaiting First IDR
            let conn_breath = 0.5 + 0.5 * (f.time_s * 5.3407).sin();
            self.ribbons.push_disc(
                HOME_STATUS_DOT_X,
                TOP_BAR_Y,
                RADIUS_STATUS_DOT,
                rgba(RGB_MINT_GLOW, (0.52 + 0.36 * conn_breath) * a),
            );
        } else if f.carplay.status == CarPlayLinkStatus::Fault {
            self.ribbons
                .push_disc(HOME_STATUS_DOT_X, TOP_BAR_Y, 5.8, rgba(RGB_AMBER_FOCUS, a));
        } else {
            self.ribbons.push_disc(
                HOME_STATUS_DOT_X,
                TOP_BAR_Y,
                RADIUS_STATUS_DOT,
                rgba(RGB_DOT_OFFLINE, a),
            );
        }

        let wifi_col = if f.carplay.live {
            rgba(RGB_WIFI_ONLINE, 0.94 * a)
        } else if f.carplay.status == CarPlayLinkStatus::Connecting {
            let conn_breath = 0.5 + 0.5 * (f.time_s * 5.3407).sin();
            rgba(RGB_MINT_GLOW, (0.64 + 0.24 * conn_breath) * a)
        } else {
            rgba(RGB_WIFI_OFFLINE, day_mix(0.56, 0.76, f.day_w) * a)
        };
        self.ribbons
            .push_wifi_icon(HOME_WIFI_X, TOP_BAR_Y, 1.16, wifi_col);

        // Real local date (when clock_valid) + CAN ambient temp (when present)
        self.str_buf.clear();
        let has_date = f.clock.valid && !f.clock.date_label.is_empty();
        match (has_date, f.clock.outside_temp_f) {
            (true, Some(temp)) => {
                let _ = write!(
                    self.str_buf,
                    "{}   ·   {temp}°F",
                    f.clock.date_label.as_str()
                );
            }
            (true, None) => {
                let _ = write!(self.str_buf, "{}", f.clock.date_label.as_str());
            }
            (false, Some(temp)) => {
                let _ = write!(self.str_buf, "{temp}°F");
            }
            (false, None) => {}
        }
        if !self.str_buf.as_str().is_empty() {
            let date_x = if f.clock.valid {
                TOP_BAR_RIGHT_X - clock_rendered_w - 18.0
            } else {
                TOP_BAR_RIGHT_X
            };
            self.text.push_text(
                self.str_buf.as_str(),
                date_x,
                TOP_BAR_Y + 1.0,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Right,
                rgba(RGB_TOPBAR_META, day_mix(0.76, 0.92, f.day_w) * a),
            );
        }
    }

    fn draw_top_bar_subscreen_status(
        &mut self,
        f: &KodoFrameState,
        sub_dot_x: f32,
        sub_wifi_x: f32,
        vw: f32,
        a: f32,
    ) {
        let dot_col = if f.carplay.live {
            rgba(RGB_EMERALD_DOT, a)
        } else if f.carplay.status == CarPlayLinkStatus::Connecting {
            let conn_breath = 0.5 + 0.5 * (f.time_s * 5.3407).sin();
            rgba(RGB_MINT_GLOW, (0.52 + 0.36 * conn_breath) * a)
        } else if f.carplay.status == CarPlayLinkStatus::Fault {
            rgba(RGB_AMBER_FOCUS, a)
        } else {
            rgba(RGB_DOT_OFFLINE, a)
        };
        self.ribbons
            .push_disc(sub_dot_x, TOP_BAR_Y, RADIUS_SUB_STATUS_DOT, dot_col);

        let wifi_col = if f.carplay.live {
            rgba(RGB_WIFI_ONLINE, 0.92 * a)
        } else if f.carplay.status == CarPlayLinkStatus::Connecting {
            let conn_breath = 0.5 + 0.5 * (f.time_s * 5.3407).sin();
            rgba(RGB_MINT_GLOW, (0.64 + 0.24 * conn_breath) * a)
        } else {
            rgba(RGB_WIFI_OFFLINE, day_mix(0.56, 0.76, f.day_w) * a)
        };
        self.ribbons
            .push_wifi_icon(sub_wifi_x, TOP_BAR_Y, 1.10, wifi_col);

        // Quiet emerald active-call timer centered at (400, 34) when visiting FM/Settings mid-call
        if let Some(call_secs) = f.volume.active_call_secs
            && vw < 0.02
        {
            let breath = 0.5 + 0.5 * (f.time_s * 1.8).sin();
            format_mm_ss(&mut self.str_buf, call_secs as f32);
            let txt_w =
                self.text
                    .measure_width(self.str_buf.as_str(), FontWeight::Medium, FONT_CAPTION);
            let total_w = 10.5 + 10.0 + txt_w;
            let left_x = SCREEN_CENTER_X - total_w * 0.5;
            let dot_x = left_x + 5.2;
            self.ribbons.push_disc(
                dot_x,
                TOP_BAR_Y,
                9.8 + 1.6 * breath,
                rgba(RGB_EMERALD_DOT, (0.16 + 0.14 * breath) * a),
            );
            self.ribbons
                .push_disc(dot_x, TOP_BAR_Y, 5.2, rgba(RGB_EMERALD_DOT, a));
            self.text.push_text(
                self.str_buf.as_str(),
                left_x + 20.5,
                TOP_BAR_Y,
                FontWeight::Medium,
                FONT_CAPTION,
                TextAlign::Left,
                rgba(RGB_MINT_GLOW, a),
            );
        }
    }

    fn draw_top_bar_audio_header(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        sub_dot_x: f32,
        a: f32,
    ) {
        let is_usb = f.audio.source == AudioSource::Usb;
        let dim_src = day_mix(0.54, 0.72, f.day_w);
        self.text.push_text(
            "FM",
            FM_TAB_TEXT_X,
            TOP_BAR_Y,
            if !is_usb {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            },
            FONT_BODY_LG,
            TextAlign::Left,
            rgba(RGB_WHITE, (if !is_usb { 1.0 } else { dim_src }) * a),
        );
        self.text.push_text(
            "USB",
            USB_TAB_TEXT_X,
            TOP_BAR_Y,
            if is_usb {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            },
            FONT_BODY_LG,
            TextAlign::Left,
            rgba(RGB_WHITE, (if is_usb { 1.0 } else { dim_src }) * a),
        );

        let badge = if is_usb {
            engine
                .usb_tracks()
                .get(f.audio.usb_idx)
                .map(|t| t.fmt.as_str())
                .filter(|s| !s.is_empty())
        } else if engine.live_rds().is_some() {
            Some("STEREO · RDS")
        } else {
            Some("FM STEREO")
        };
        if let Some(badge) = badge {
            self.text.push_text(
                badge,
                sub_dot_x - 20.0,
                TOP_BAR_Y,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Right,
                rgba(RGB_TOPBAR_META, day_mix(0.78, 0.92, f.day_w) * a),
            );
        }
    }

    fn draw_top_bar_vehicle_header(&mut self, f: &KodoFrameState, sub_dot_x: f32, a: f32) {
        let day_boost = 1.0 + 0.12 * f.day_w;
        match f.nav_route {
            NavRoute::VehicleWarningsList => {
                self.text.push_text(
                    "Maintenance",
                    60.0,
                    TOP_BAR_Y,
                    FontWeight::Regular,
                    22.0,
                    TextAlign::Left,
                    [203.0 / 255.0, 213.0 / 255.0, 225.0 / 255.0, 0.84 * a],
                );
                self.text.push_text(
                    "Warnings",
                    SCREEN_CENTER_X,
                    TOP_BAR_Y,
                    FontWeight::Semibold,
                    24.0,
                    TextAlign::Center,
                    rgba(RGB_WHITE, a),
                );
                if let Some(sev) = f.warnings.highest_severity {
                    let (_, text_rgb) = warning_severity_palette(sev);
                    self.str_buf.clear();
                    let _ = write!(self.str_buf, "{} Active", f.warnings.count());
                    self.text.push_text(
                        self.str_buf.as_str(),
                        sub_dot_x - 20.0,
                        TOP_BAR_Y,
                        FontWeight::Semibold,
                        21.0,
                        TextAlign::Right,
                        rgba(text_rgb, a),
                    );
                }
            }
            NavRoute::VehicleWarningDetail(detail_id) => {
                self.text.push_text(
                    "Warnings",
                    60.0,
                    TOP_BAR_Y,
                    FontWeight::Medium,
                    22.0,
                    TextAlign::Left,
                    [226.0 / 255.0, 232.0 / 255.0, 240.0 / 255.0, 0.88 * a],
                );
                let total = f.warnings.count();
                if total > 0 {
                    let pos = f.warnings.position(detail_id).unwrap_or(0);
                    self.str_buf.clear();
                    let _ = write!(self.str_buf, "{} / {}", pos + 1, total);
                    self.text.push_text(
                        self.str_buf.as_str(),
                        SCREEN_CENTER_X,
                        TOP_BAR_Y,
                        FontWeight::Medium,
                        22.0,
                        TextAlign::Center,
                        [148.0 / 255.0, 163.0 / 255.0, 184.0 / 255.0, 0.88 * a],
                    );
                }
            }
            _ => self.draw_top_bar_vehicle_tabs(f, a, day_boost),
        }
    }

    fn draw_top_bar_vehicle_tabs(&mut self, f: &KodoFrameState, a: f32, day_boost: f32) {
        let has_ieloop = f.vehicle.ieloop_equipped;
        let in_tabs = f.vehicle.zone == VehicleZone::Tabs;
        let dim_tab = day_mix(0.62, 0.78, f.day_w);
        let tabs_all: &[VehicleTab] = if has_ieloop {
            &VehicleTab::ALL
        } else {
            &VehicleTab::ALL[1..]
        };
        for &tab in tabs_all {
            let tx = vehicle_tab_x_for(tab.index(), has_ieloop);
            let is_active = f.vehicle.tab == tab;
            let sz = if is_active { 23.0 } else { 22.0 };
            let weight = if is_active {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            };
            let col = if is_active {
                rgba(RGB_WHITE, (if in_tabs { 1.0 } else { 0.90 }) * a)
            } else {
                [226.0 / 255.0, 232.0 / 255.0, 240.0 / 255.0, dim_tab * a]
            };
            self.text.push_text(
                tab.title(),
                tx,
                VEHICLE_TAB_Y,
                weight,
                sz,
                TextAlign::Center,
                col,
            );
            // Quiet 6 px status dot beside Maintenance when active warnings exist
            if tab == VehicleTab::Maintenance
                && let Some(sev) = f.warnings.highest_severity
            {
                let (dot_rgb, _) = warning_severity_palette(sev);
                let label_w = self.text.measure_width(tab.title(), weight, sz);
                let dot_x = tx + label_w * 0.5 + 10.0;
                let dot_y = VEHICLE_TAB_Y - 6.0;
                self.ribbons.push_radial_glow(
                    dot_x,
                    dot_y,
                    10.0,
                    0.14,
                    rgba(dot_rgb, (0.34 * a * day_boost).min(1.0)),
                );
                self.ribbons.push_disc(dot_x, dot_y, 3.2, rgba(dot_rgb, a));
            }
        }
        // Tapered sky-cyan focus beam under the active top-bar tab (`y = 54`); dims to a quiet
        // breadcrumb while Commander focus is down in Actions so strictly ONE focus dominates.
        let beam_a = (if in_tabs { 0.92 } else { 0.30 }) * a * day_boost;
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (f.vehicle.tab_x, VEHICLE_TAB_BEAM_Y),
            span_radius: 52.0,
            taper_power: 1.45,
            half_w: 5.4,
            falloff_rate: 0.55,
            color: [
                56.0 / 255.0,
                189.0 / 255.0,
                248.0 / 255.0,
                (0.34 * beam_a).min(1.0),
            ],
            steps: 24,
        });
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (f.vehicle.tab_x, VEHICLE_TAB_BEAM_Y),
            span_radius: 48.0,
            taper_power: 1.35,
            half_w: 3.2,
            falloff_rate: 1.25,
            color: [
                186.0 / 255.0,
                230.0 / 255.0,
                253.0 / 255.0,
                (0.92 * beam_a).min(1.0),
            ],
            steps: 24,
        });
    }
}
