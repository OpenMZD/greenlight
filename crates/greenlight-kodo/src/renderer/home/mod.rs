//! PASS 5: Unified Spatial Home <-> Device Horizon <-> In-Place Pairing 3D plane (Z=1).

mod arc_and_status;
mod device_horizon;

use std::f32::consts::PI;

use super::KodoRenderer;
use crate::layout::{HOME_BEAD_PITCH, HOME_BEAD_START_X, HOME_BEAD_Y, home_bead_x};
use crate::renderer::geometry::{HomeHorizonStyle, SilkWaveStyle, smoothstep};
use crate::state::{
    AudioSource, CarPlayLinkStatus, HOME_STOP_CARPLAY, HOME_STOP_FM, HOME_STOP_MAPS,
    HOME_STOP_SETTINGS, HOME_STOP_VEHICLE, KodoEngine, KodoFrameState, PAIRING_WINDOW_SECS,
    ease_out_cubic_01,
};
use crate::tokens::{HINGE_HOME_Y, SCREEN_CENTER_X, rgba};

/// One-shot hint shown on Home Stop 0 and Device Horizon immediately after a fresh Bluetooth bond
/// while iOS presents its first-time CarPlay consent prompts.
pub(crate) const JUST_PAIRED_HINT_COPY: &str = "Allow CarPlay on your iPhone";

/// Pre-computed per-frame First Breath wake choreography and dive/pairing blend factors.
pub(super) struct HomeChoreography {
    pub(super) plane_text_gate: f32,
    pub(super) stage1_horiz: f32,
    pub(super) stage2_glyph: f32,
    pub(super) stage3_hero: f32,
    pub(super) glyph_wake_lift: f32,
    pub(super) hero_wake_lift: f32,
    pub(super) flank_wake_lift: f32,
    pub(super) sub_wake_lift: f32,
    pub(super) text_alpha: f32,
    pub(super) dive: f32,
    pub(super) dive_e: f32,
    pub(super) dive_travel: f32,
    pub(super) pair_m: f32,
    pub(super) home_fade: f32,
    pub(super) glyph_a: f32,
    pub(super) hero_a: f32,
    pub(super) flank_a: f32,
}

impl HomeChoreography {
    fn from_frame(f: &KodoFrameState, ui_gate: f32) -> Self {
        let plane_text_gate = ui_gate * smoothstep(0.50, 0.90, f.screen_w[0]);
        // Cohesive 520 ms 4-stage First Breath choreography (per-stage easeOutCubic,
        // zero Y-lift on ACC-OFF exhale):
        //   Stage 1 (0-260 ms, u 0.00..0.50): Mist halo & Curved Horizon
        //   Stage 2 (90-330 ms, u 0.17..0.63): Focal glyph & carrier arcs (+14 -> 0 px lift)
        //   Stage 3 (150-400 ms, u 0.29..0.77): Hero title (+10 -> 0 px); flanking (+30 ms)
        //   Stage 4 (240-520 ms, u 0.46..1.00): Live subtitle & Mercury beads (+6 -> 0 px)
        let (stage1_horiz, stage2_glyph, stage3_hero, stage3_flank, stage4_sub, revealing) =
            if f.awake {
                let u = f.wake_reveal_u.clamp(0.0, 1.0);
                (
                    ease_out_cubic_01(u / 0.50),
                    ease_out_cubic_01((u - 0.17) / 0.46),
                    ease_out_cubic_01((u - 0.29) / 0.48),
                    ease_out_cubic_01((u - 0.35) / 0.46),
                    ease_out_cubic_01((u - 0.46) / 0.54),
                    u < 0.999,
                )
            } else {
                let hw = smoothstep(0.58, 0.94, f.wake);
                let wt = f.wake_text.clamp(0.0, 1.0);
                (hw, wt, wt, wt, wt, false)
            };
        let glyph_wake_lift = if revealing {
            (1.0 - stage2_glyph) * 14.0
        } else {
            0.0
        };
        let hero_wake_lift = if revealing {
            (1.0 - stage3_hero) * 10.0
        } else {
            0.0
        };
        let flank_wake_lift = if revealing {
            (1.0 - stage3_flank) * 10.0
        } else {
            0.0
        };
        let sub_wake_lift = if revealing {
            (1.0 - stage4_sub) * 6.0
        } else {
            0.0
        };
        let text_alpha = plane_text_gate * stage4_sub;
        let dive = f.pairing.dive_s.clamp(0.0, 1.0);
        let dive_e = ease_out_cubic_01(dive);
        let dive_travel = dive_e + (f.pairing.dive_s - dive).clamp(-0.08, 0.08);
        let pair_m = f.pairing.morph_s.clamp(0.0, 1.0);
        let home_fade = 1.0 - smoothstep(0.0, 0.75, dive);
        let glyph_a = home_fade * plane_text_gate * stage2_glyph;
        let hero_a = home_fade * plane_text_gate * stage3_hero;
        let flank_a = home_fade * plane_text_gate * stage3_flank;

        Self {
            plane_text_gate,
            stage1_horiz,
            stage2_glyph,
            stage3_hero,
            glyph_wake_lift,
            hero_wake_lift,
            flank_wake_lift,
            sub_wake_lift,
            text_alpha,
            dive,
            dive_e,
            dive_travel,
            pair_m,
            home_fade,
            glyph_a,
            hero_a,
            flank_a,
        }
    }
}

impl KodoRenderer {
    pub(super) fn draw_home_plane(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        home_vis: f32,
        ui_gate: f32,
        day_boost: f32,
    ) {
        let mvp = f.pose_home.to_mvp_800x480();
        let ch = HomeChoreography::from_frame(f, ui_gate);
        let items = engine.home_items();
        let count = if items.is_empty() { 5 } else { items.len() };

        self.ribbons.clear();
        self.text.clear();

        // 0. Fallback radial glow only if mist/composite shaders were not pre-warmed.
        let fb_w = (1.0 - self.mist_state.fade).clamp(0.0, 1.0)
            * home_vis
            * (1.0 - f.bg_weights[HOME_STOP_FM]).clamp(0.0, 1.0);
        if fb_w > 0.015 {
            let glow_rgb = [
                (f.col_a[0] + 0.14).min(1.0),
                (f.col_a[1] + 0.14).min(1.0),
                (f.col_a[2] + 0.14).min(1.0),
            ];
            self.ribbons.push_gaussian_aura(
                SCREEN_CENTER_X,
                250.0,
                88.0,
                22.0,
                rgba(glow_rgb, (0.14 + 0.06 * f.day_w) * fb_w),
            );
        }

        // 1. Shared Curved Kodo Horizon (y = 266)
        self.draw_home_horizon(engine, f, &ch, home_vis, day_boost);

        // 2. Stop-specific organic light sculptures
        self.draw_home_sculptures(f, &ch, home_vis, day_boost);

        // 3. Stage 2 lifts the active Home emblem into place.
        if ch.glyph_a > 0.015 {
            let cy = 144.0 + ch.glyph_wake_lift - ch.dive_travel * 32.0;
            // The ring, radio waves and compass share one continuous pair of arcs.
            if f.audio.source == AudioSource::Fm && f.home_scroll < HOME_STOP_MAPS as f32 {
                self.ribbons.push_radio_transition(
                    (SCREEN_CENTER_X, cy),
                    f.home_scroll.max(0.0),
                    f.time_s,
                    ch.glyph_a,
                );
            } else {
                self.ribbons.push_morphing_glyph(
                    (&f.glyph_a, &f.glyph_b),
                    (SCREEN_CENTER_X, cy),
                    f.home_scroll,
                    ch.glyph_a,
                    f.time_s,
                );
            }
        }

        // 4. Layer A: Home arc destinations
        self.draw_home_arc_destinations(engine, f, &ch, count);

        // 5. Home below-horizon status
        self.draw_home_below_horizon_status(engine, f, &ch);

        // 6. Layer B: Spatial Device Horizon
        self.draw_home_device_horizon(engine, f, &ch, day_boost);

        // 7. Layer C: Bloomed in-place Pairing View
        self.draw_home_pairing_layer(f, &ch, day_boost);

        // 8. 5-bead liquid-mercury Home indicator
        self.draw_home_mercury_beads(f, &ch, count, day_boost);

        self.flush_ribbons(&mvp, false);
        self.flush_text(&mvp, false);
    }

    fn draw_home_horizon(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ch: &HomeChoreography,
        home_vis: f32,
        day_boost: f32,
    ) {
        let horiz_vis =
            (1.0 - f.bg_weights[HOME_STOP_FM] * 0.72 * ch.home_fade) * ch.stage1_horiz * home_vis;
        if ch.dive <= 0.01 {
            self.ribbons.push_home_horizon(HomeHorizonStyle {
                bg_z: f.bg_weights[HOME_STOP_SETTINGS],
                cobalt_tint: f.bg_weights[HOME_STOP_MAPS],
                col_a: f.col_a,
                cp_wave: f.cp_wave,
                ripple: f.ripple,
                vis: horiz_vis,
                day_boost,
            });
            return;
        }

        let devices = engine.paired_devices();
        let any_connected = f.carplay.live;
        let any_connecting = !f.carplay.live
            && ((0..devices.len()).any(|i| engine.is_device_carplay_connecting(i))
                || f.carplay.status == CarPlayLinkStatus::Connecting);

        let pair_horiz_w = ch.dive * ch.pair_m;
        let horiz_rgb = if pair_horiz_w > 0.35 {
            [0.490, 0.827, 0.988] // #7DD3FC sapphire-ice Pairing Horizon
        } else if any_connected || any_connecting {
            [0.431, 0.906, 0.718] // #6EE7B7 emerald-mint Connected/Connecting Horizon
        } else {
            [0.847, 0.910, 0.980] // cool silver idle Horizon
        };
        let vis_session = f.pairing.visual_session;
        let prog_frac = if pair_horiz_w > 0.15 {
            Some(if vis_session.is_active() {
                (vis_session.remaining_s() / PAIRING_WINDOW_SECS).clamp(0.0, 1.0)
            } else {
                0.0
            })
        } else {
            None
        };
        self.ribbons.push_tinted_curved_horizon(
            HINGE_HOME_Y,
            19.0,
            horiz_rgb,
            prog_frac,
            horiz_vis,
            day_boost,
        );
        // Quiet flowing luminous bead along the Horizon while connecting a phone
        if any_connecting && pair_horiz_w < 0.20 {
            let flow_t = (f.time_s * 0.72).rem_euclid(1.0);
            let px = 120.0 + 560.0 * flow_t;
            let hnx = (px - SCREEN_CENTER_X) / 350.0;
            let py = HINGE_HOME_Y + hnx * hnx * 19.0;
            let edge_fade = (flow_t * PI).sin();
            self.ribbons.push_radial_glow(
                px,
                py,
                56.0,
                0.06,
                [0.431, 0.906, 0.718, 0.42 * edge_fade * horiz_vis],
            );
            self.ribbons.push_radial_glow(
                px,
                py,
                20.0,
                0.14,
                [1.0, 1.0, 1.0, 0.78 * edge_fade * horiz_vis],
            );
        }
    }

    fn draw_home_sculptures(
        &mut self,
        f: &KodoFrameState,
        ch: &HomeChoreography,
        home_vis: f32,
        day_boost: f32,
    ) {
        let sculpture_vis = home_vis * ch.stage2_glyph * (1.0 - smoothstep(0.0, 0.65, ch.dive));
        if sculpture_vis <= 0.015 {
            return;
        }
        if f.bg_weights[HOME_STOP_CARPLAY] > 0.03 {
            let connecting_breath = if f.carplay.status == CarPlayLinkStatus::Connecting {
                0.92 + 0.16 * (f.time_s * 2.1).sin()
            } else {
                1.0
            };
            self.ribbons.push_carplay_carrier_arcs(
                f.col_a,
                f.time_s,
                f.bg_weights[HOME_STOP_CARPLAY] * sculpture_vis * connecting_breath,
                day_boost,
            );
        }
        if f.bg_weights[HOME_STOP_FM] > 0.03 {
            let rgb = [
                (f.col_a[0] + 0.36).min(1.0),
                (f.col_a[1] + 0.36).min(1.0),
                (f.col_a[2] + 0.36).min(1.0),
            ];
            let amp = (0.56 + 0.16 * f.audio.audio_rms) * f.bg_weights[HOME_STOP_FM];
            self.ribbons.push_woven_silk_wave(SilkWaveStyle {
                base_y: 266.0,
                focus_x: 400.0,
                amp_scale: amp,
                t_sec: f.time_s,
                base_rgb: rgb,
                cp_wave: f.cp_wave,
                alpha: 0.75 * f.bg_weights[HOME_STOP_FM] * sculpture_vis * day_boost,
            });
        }
        if f.bg_weights[HOME_STOP_VEHICLE] > 0.03 && !self.vehicle_3d_uses_3d_pipeline(f) {
            // 2D fallback kinetic energy pulse along the curved Kodo horizon when depth16/3D is off
            let vw = f.bg_weights[HOME_STOP_VEHICLE] * sculpture_vis * day_boost;
            let flow_u = (f.time_s * 0.24).rem_euclid(1.0);
            let px = 140.0 + 520.0 * flow_u;
            let hnx = (px - SCREEN_CENTER_X) / 350.0;
            let py = HINGE_HOME_Y + hnx * hnx * 19.0;
            let edge_fade = (flow_u * PI).sin();
            self.ribbons.push_radial_glow(
                px,
                py,
                48.0,
                0.07,
                [0.220, 0.741, 0.973, 0.26 * edge_fade * vw],
            );
            self.ribbons.push_radial_glow(
                px,
                py,
                16.0,
                0.16,
                [0.655, 0.953, 0.816, 0.52 * edge_fade * vw],
            );
        }
        if f.bg_weights[HOME_STOP_SETTINGS] > 0.03 {
            self.ribbons.push_settings_orbital_rings(
                f.col_a,
                f.time_s,
                f.bg_weights[HOME_STOP_SETTINGS] * sculpture_vis,
                day_boost,
            );
        }
    }

    fn draw_home_mercury_beads(
        &mut self,
        f: &KodoFrameState,
        ch: &HomeChoreography,
        count: usize,
        day_boost: f32,
    ) {
        let merc_vis = ch.text_alpha * ch.home_fade;
        if merc_vis <= 0.015 {
            return;
        }
        let bead_a = merc_vis * day_boost;
        let by = HOME_BEAD_Y + ch.sub_wake_lift;
        let first_x = home_bead_x(0);
        let last_x = home_bead_x(count.saturating_sub(1));
        self.ribbons.push_segment(
            (first_x - 14.0, by),
            (last_x + 14.0, by),
            1.0,
            [0.96, 0.98, 1.0, (0.14 * bead_a).min(1.0)],
            true,
        );
        let max_s = count.saturating_sub(1) as f32;
        let lead_x = HOME_BEAD_START_X + f.dot_pos[0].clamp(-0.22, max_s + 0.22) * HOME_BEAD_PITCH;
        let trail_x = HOME_BEAD_START_X + f.dot_pos[1].clamp(-0.22, max_s + 0.22) * HOME_BEAD_PITCH;
        let glow_rgb = [
            (f.col_a[0] + 0.26).min(1.0),
            (f.col_a[1] + 0.26).min(1.0),
            (f.col_a[2] + 0.26).min(1.0),
        ];
        self.ribbons.push_radial_glow(
            lead_x,
            by,
            24.0,
            0.14,
            [
                glow_rgb[0],
                glow_rgb[1],
                glow_rgb[2],
                (0.30 * bead_a).min(1.0),
            ],
        );
        for i in 0..count {
            let bx = home_bead_x(i);
            let foc = (1.0 - (i as f32 - f.dot_pos[0]).abs()).clamp(0.0, 1.0);
            let r = 2.6 + foc * 2.0;
            self.ribbons.push_disc(
                bx,
                by,
                r,
                [0.96, 0.98, 1.0, ((0.36 + 0.56 * foc) * bead_a).min(1.0)],
            );
        }
        // Spring-lagged liquid-mercury droplet connecting trail -> lead bead
        if (lead_x - trail_x).abs() > 0.5 {
            self.ribbons.push_segment(
                (trail_x, by),
                (lead_x, by),
                8.4,
                [0.97, 0.985, 1.0, (0.96 * bead_a).min(1.0)],
                true,
            );
        } else {
            self.ribbons
                .push_disc(lead_x, by, 4.6, [0.98, 0.99, 1.0, (0.98 * bead_a).min(1.0)]);
        }
    }
}
