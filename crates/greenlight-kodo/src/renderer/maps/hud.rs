//! Quiet edge HUD for Offline Vector Maps (turn-by-turn banner, scale bar, compass, zoom, ETA).

use core::fmt::Write;

use crate::SCREEN_W;
use crate::layout::{
    MAPS_COMPASS_X, MAPS_COMPASS_Y, MAPS_RECENTER_X, MAPS_RECENTER_Y, MAPS_ZOOM_MINUS_Y,
    MAPS_ZOOM_PLUS_Y, MAPS_ZOOM_X,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::BeamSpec;
use crate::state::{KodoFrameState, MapGuidanceUiState, format_map_distance_imperial};

impl KodoRenderer {
    pub(super) fn draw_maps_hud(
        &mut self,
        f: &KodoFrameState,
        maps_vis: f32,
        ui_vis: f32,
        alpha: f32,
    ) {
        // 6a. Top 0..64 px feathered obsidian gradient under unified Top Bar
        self.ribbons.push_gradient_rect(
            0.0,
            0.0,
            SCREEN_W as f32,
            64.0,
            [0.0, 0.0, 0.0, 0.78 * maps_vis],
            [0.0, 0.0, 0.0, 0.0],
        );

        // 6b. Active Turn-by-Turn Banner
        self.draw_maps_tbt_banner(f, maps_vis, alpha);

        // 6c-6e. Bottom-left scale / no-GPS, bottom-right compass, right-margin zoom
        self.draw_maps_scale_and_controls(f, maps_vis, alpha);

        // 6f. Bottom-center ETA / CarPlay Nav Active / Recenter whisper
        self.draw_maps_bottom_whisper(f, maps_vis, ui_vis);
    }

    fn draw_maps_tbt_banner(&mut self, f: &KodoFrameState, maps_vis: f32, alpha: f32) {
        let m = &f.map;
        match m.guidance_state {
            MapGuidanceUiState::Idle | MapGuidanceUiState::YieldedToCarPlay => return,
            MapGuidanceUiState::OffRoute
            | MapGuidanceUiState::Arrived
            | MapGuidanceUiState::Navigating => {}
        }

        // Deep feathered upper-left obsidian shadow (zero hard card box)
        self.ribbons.push_gaussian_aura(
            220.0,
            104.0,
            215.0,
            58.0,
            [0.0, 0.0, 0.0, 0.72 * maps_vis],
        );
        self.ribbons.push_gaussian_aura(
            205.0,
            104.0,
            148.0,
            38.0,
            [0.0, 0.0, 0.0, 0.84 * maps_vis],
        );

        match m.guidance_state {
            MapGuidanceUiState::OffRoute => self.draw_maps_tbt_off_route(maps_vis, alpha),
            MapGuidanceUiState::Arrived => self.draw_maps_tbt_arrived(f, maps_vis, alpha),
            MapGuidanceUiState::Navigating => self.draw_maps_tbt_navigating(f, maps_vis, alpha),
            MapGuidanceUiState::Idle | MapGuidanceUiState::YieldedToCarPlay => {}
        }
    }

    fn draw_maps_tbt_off_route(&mut self, maps_vis: f32, alpha: f32) {
        self.ribbons.push_maneuver_arrow(
            96.0,
            104.0,
            36.0,
            greenlight_maps::HudManeuver::OffRoute,
            [0.961, 0.620, 0.043, alpha],
        );
        self.text.push_text(
            "Off Route",
            133.2,
            92.2,
            FontWeight::Medium,
            30.0,
            TextAlign::Left,
            [0.0, 0.0, 0.0, 0.85 * alpha],
        );
        self.text.push_text(
            "Off Route",
            132.0,
            91.0,
            FontWeight::Medium,
            30.0,
            TextAlign::Left,
            [0.992, 0.902, 0.541, alpha],
        );
        self.text.push_text(
            "Return to highlighted route",
            133.0,
            127.0,
            FontWeight::Regular,
            23.0,
            TextAlign::Left,
            [0.0, 0.0, 0.0, 0.85 * alpha],
        );
        self.text.push_text(
            "Return to highlighted route",
            132.0,
            126.0,
            FontWeight::Regular,
            23.0,
            TextAlign::Left,
            [0.835, 0.871, 0.914, alpha],
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (248.0, 146.0),
            span_radius: 178.0,
            taper_power: 1.0,
            half_w: 3.2,
            falloff_rate: 1.2,
            color: [0.961, 0.620, 0.043, 0.72 * maps_vis],
            steps: 36,
        });
    }

    fn draw_maps_tbt_arrived(&mut self, f: &KodoFrameState, maps_vis: f32, alpha: f32) {
        let m = &f.map;
        self.ribbons.push_maneuver_arrow(
            96.0,
            104.0,
            36.0,
            greenlight_maps::HudManeuver::Arrive,
            [0.204, 0.827, 0.600, alpha],
        );
        self.text.push_text(
            "Arrived",
            133.2,
            92.2,
            FontWeight::Medium,
            32.0,
            TextAlign::Left,
            [0.0, 0.0, 0.0, 0.85 * alpha],
        );
        self.text.push_text(
            "Arrived",
            132.0,
            91.0,
            FontWeight::Medium,
            32.0,
            TextAlign::Left,
            [0.655, 0.953, 0.816, alpha],
        );
        let dest = if !m.destination_name.is_empty() {
            m.destination_name.as_str()
        } else {
            "Destination Reached"
        };
        self.text.push_truncated(
            dest,
            340.0,
            [133.0, 127.0],
            FontWeight::Regular,
            23.0,
            TextAlign::Left,
            [0.0, 0.0, 0.0, 0.85 * alpha],
        );
        self.text.push_truncated(
            dest,
            340.0,
            [132.0, 126.0],
            FontWeight::Regular,
            23.0,
            TextAlign::Left,
            [0.835, 0.871, 0.914, alpha],
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (248.0, 146.0),
            span_radius: 178.0,
            taper_power: 1.0,
            half_w: 3.2,
            falloff_rate: 1.2,
            color: [0.204, 0.827, 0.600, 0.72 * maps_vis],
            steps: 36,
        });
    }

    fn draw_maps_tbt_navigating(&mut self, f: &KodoFrameState, maps_vis: f32, alpha: f32) {
        let m = &f.map;
        self.ribbons.push_maneuver_arrow(
            96.0,
            104.0,
            38.0,
            m.maneuver,
            [0.376, 0.647, 0.980, alpha],
        );
        if let greenlight_maps::HudManeuver::RoundaboutExit(exit) = m.maneuver
            && exit > 0
        {
            let mut number = crate::renderer::geometry::StackStr::<3>::new();
            write!(number, "{exit}").expect("u8 fits in three digits");
            let sx = match exit {
                1..=9 => 1.0,
                10..=99 => 0.69,
                _ => 0.46,
            };
            self.text.push_text_scaled(
                number.as_str(),
                [97.2, 105.2],
                FontWeight::Semibold,
                22.0,
                TextAlign::Center,
                [0.0, 0.0, 0.0, 0.85 * alpha],
                [sx, 1.0],
            );
            self.text.push_text_scaled(
                number.as_str(),
                [96.0, 104.0],
                FontWeight::Semibold,
                22.0,
                TextAlign::Center,
                [0.85, 0.94, 1.0, alpha],
                [sx, 1.0],
            );
        }
        let dist_str = format_map_distance_imperial(m.distance_to_maneuver_m);
        self.text.push_text(
            dist_str.as_str(),
            133.2,
            91.2,
            FontWeight::Medium,
            36.0,
            TextAlign::Left,
            [0.0, 0.0, 0.0, 0.85 * alpha],
        );
        self.text.push_text(
            dist_str.as_str(),
            132.0,
            90.0,
            FontWeight::Medium,
            36.0,
            TextAlign::Left,
            [1.0, 1.0, 1.0, alpha],
        );
        if !m.road_name.is_empty() {
            self.text.push_truncated(
                m.road_name.as_str(),
                340.0,
                [133.0, 127.0],
                FontWeight::Regular,
                23.0,
                TextAlign::Left,
                [0.0, 0.0, 0.0, 0.85 * alpha],
            );
            self.text.push_truncated(
                m.road_name.as_str(),
                340.0,
                [132.0, 126.0],
                FontWeight::Regular,
                23.0,
                TextAlign::Left,
                [0.835, 0.871, 0.914, alpha],
            );
        }
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (248.0, 146.0),
            span_radius: 178.0,
            taper_power: 1.0,
            half_w: 3.2,
            falloff_rate: 1.2,
            color: [0.376, 0.647, 0.980, 0.72 * maps_vis],
            steps: 36,
        });
    }

    fn draw_maps_scale_and_controls(&mut self, f: &KodoFrameState, maps_vis: f32, alpha: f32) {
        let m = &f.map;
        if m.gps_valid {
            self.ribbons
                .push_map_scale_bracket(28.0, 456.0, m.scale_bar_px, maps_vis);
            self.text.push_text(
                m.scale_bar_label.as_str(),
                29.2,
                437.2,
                FontWeight::Regular,
                22.0,
                TextAlign::Left,
                [0.0, 0.0, 0.0, 0.85 * alpha],
            );
            self.text.push_text(
                m.scale_bar_label.as_str(),
                28.0,
                436.0,
                FontWeight::Regular,
                22.0,
                TextAlign::Left,
                [0.835, 0.871, 0.914, 0.94 * alpha],
            );
        } else {
            self.text.push_text(
                "Searching for GPS…",
                29.2,
                449.2,
                FontWeight::Regular,
                22.0,
                TextAlign::Left,
                [0.0, 0.0, 0.0, 0.85 * alpha],
            );
            self.text.push_text(
                "Searching for GPS…",
                28.0,
                448.0,
                FontWeight::Regular,
                22.0,
                TextAlign::Left,
                [0.680, 0.740, 0.820, 0.94 * alpha],
            );
        }

        // Bottom-right north compass needle (758, 446)
        self.ribbons.push_compass_needle(
            MAPS_COMPASS_X,
            MAPS_COMPASS_Y,
            m.camera_heading_deg.to_radians(),
            maps_vis,
        );

        // Quiet right-margin single-finger touch zoom ("+" at 758,212; "-" at 758,268)
        self.ribbons.push_map_zoom_controls(
            MAPS_ZOOM_X,
            MAPS_ZOOM_PLUS_Y,
            MAPS_ZOOM_MINUS_Y,
            maps_vis,
        );
    }

    fn draw_maps_bottom_whisper(&mut self, f: &KodoFrameState, maps_vis: f32, ui_vis: f32) {
        let m = &f.map;
        let follow_vis = (1.0 - m.recenter_w).clamp(0.0, 1.0) * maps_vis;
        if follow_vis > 0.02 && m.guidance_state == MapGuidanceUiState::Navigating {
            let eta_min = ((m.eta_seconds + 30) / 60).max(1);
            let rem_str = format_map_distance_imperial(m.remaining_distance_m);
            self.str_buf.clear();
            let _ = write!(self.str_buf, "{eta_min} min  ·  {}", rem_str.as_str());
            self.ribbons.push_gaussian_aura(
                400.0,
                450.0,
                112.0,
                22.0,
                [0.0, 0.0, 0.0, 0.62 * follow_vis],
            );
            self.text.push_text(
                self.str_buf.as_str(),
                401.2,
                450.2,
                FontWeight::Regular,
                23.0,
                TextAlign::Center,
                [0.0, 0.0, 0.0, 0.85 * follow_vis * ui_vis],
            );
            self.text.push_text(
                self.str_buf.as_str(),
                400.0,
                449.0,
                FontWeight::Regular,
                23.0,
                TextAlign::Center,
                [0.835, 0.871, 0.914, 0.95 * follow_vis * ui_vis],
            );
        } else if follow_vis > 0.02 && m.guidance_state == MapGuidanceUiState::YieldedToCarPlay {
            self.ribbons.push_gaussian_aura(
                400.0,
                450.0,
                118.0,
                20.0,
                [0.0, 0.0, 0.0, 0.56 * follow_vis],
            );
            self.text.push_text(
                "CarPlay Nav Active",
                401.2,
                450.2,
                FontWeight::Regular,
                22.0,
                TextAlign::Center,
                [0.0, 0.0, 0.0, 0.85 * follow_vis * ui_vis],
            );
            self.text.push_text(
                "CarPlay Nav Active",
                400.0,
                449.0,
                FontWeight::Regular,
                22.0,
                TextAlign::Center,
                [0.655, 0.953, 0.816, 0.86 * follow_vis * ui_vis],
            );
        }

        if m.recenter_w > 0.01 {
            let rw = (m.recenter_w * maps_vis).clamp(0.0, 1.0);
            self.ribbons.push_recenter_reticle(400.0, 240.0, rw);
            self.ribbons
                .push_gaussian_aura(400.0, 448.0, 84.0, 24.0, [0.0, 0.0, 0.0, 0.62 * rw]);
            self.text.push_text(
                "Recenter",
                MAPS_RECENTER_X + 1.2,
                MAPS_RECENTER_Y + 1.2,
                FontWeight::Medium,
                23.0,
                TextAlign::Center,
                [0.0, 0.0, 0.0, 0.85 * rw * ui_vis],
            );
            self.text.push_text(
                "Recenter",
                MAPS_RECENTER_X,
                MAPS_RECENTER_Y,
                FontWeight::Medium,
                23.0,
                TextAlign::Center,
                [0.729, 0.902, 0.992, rw * ui_vis],
            );
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (MAPS_RECENTER_X, MAPS_RECENTER_Y + 19.0),
                span_radius: 64.0,
                taper_power: 1.2,
                half_w: 3.6,
                falloff_rate: 1.2,
                color: [0.576, 0.773, 0.992, 0.78 * rw],
                steps: 28,
            });
        }
    }
}
