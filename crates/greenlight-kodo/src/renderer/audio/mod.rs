//! PASS 7: FM Radio & USB Music audio player 3D plane (Z=2).

mod fm;
mod usb;

use super::KodoRenderer;
use crate::renderer::geometry::{SilkWaveStyle, smoothstep};
use crate::state::{AudioSource, FmMode, KodoEngine, KodoFrameState};

impl KodoRenderer {
    pub(super) fn draw_fm_plane(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        fm_vis: f32,
        ui_vis: f32,
        day_boost: f32,
    ) {
        let mvp = f.pose_fm.to_mvp_800x480();
        let plane_alpha = ui_vis * smoothstep(0.50, 0.90, f.screen_w[2]);
        let is_usb = f.audio.source == AudioSource::Usb;
        let fm_unavailable = !is_usb && !f.audio.fm_tuner_available;
        let is_fine = !is_usb && !fm_unavailable && f.audio.fm_mode == FmMode::FineTune;
        let fm_only = 1.0 - f.audio.usb_w;
        let usb_empty = is_usb && engine.usb_tracks().is_empty();

        self.ribbons.clear();
        self.text.clear();

        let (live_amp, fm_rgb) = self.draw_audio_wave_and_needle(
            f,
            fm_only,
            usb_empty,
            fm_unavailable,
            fm_vis,
            day_boost,
        );

        if fm_only > 0.02 && !fm_unavailable {
            self.draw_fm_preset_nodes(engine, f, fm_only, live_amp, fm_rgb, fm_vis, day_boost);
        }

        if is_usb {
            let tracks = engine.usb_tracks();
            if let Some(trk) = tracks.get(f.audio.usb_idx) {
                self.draw_usb_now_playing(f, trk, plane_alpha);
                self.draw_usb_track_strip(f, tracks, plane_alpha);
            } else {
                self.draw_usb_empty_state(f, plane_alpha);
            }
        } else if fm_unavailable {
            self.draw_fm_unavailable_state(f, plane_alpha);
        } else {
            self.draw_fm_hero_and_rds(engine, f, is_fine, plane_alpha);
            self.draw_fm_scale_and_presets(engine, f, is_fine, plane_alpha);
        }

        self.flush_ribbons(&mvp, false);
        self.flush_text(&mvp, false);
    }

    fn draw_audio_wave_and_needle(
        &mut self,
        f: &KodoFrameState,
        fm_only: f32,
        usb_empty: bool,
        fm_unavailable: bool,
        fm_vis: f32,
        day_boost: f32,
    ) -> (f32, [f32; 3]) {
        // 1. 7-strand audio-breathing woven silk wave
        let calm_empty = usb_empty || fm_unavailable;
        let live_amp = if calm_empty {
            0.14
        } else {
            f.audio.fm_energy * (0.86 + 0.34 * f.audio.audio_rms)
        };
        let fine_tint = (f.audio.fm_fine_w * fm_only).clamp(0.0, 1.0);
        let fm_rgb = if usb_empty {
            [0.64, 0.78, 0.96]
        } else if fm_unavailable {
            [0.88, 0.82, 0.74]
        } else {
            [
                0.95 + (0.72 - 0.95) * fine_tint,
                0.95,
                0.96 + (0.84 - 0.96) * fine_tint,
            ]
        };
        self.ribbons.push_woven_silk_wave(SilkWaveStyle {
            base_y: 266.0,
            focus_x: if calm_empty {
                400.0
            } else {
                f.audio.fm_needle_x
            },
            amp_scale: live_amp,
            t_sec: f.time_s,
            base_rgb: fm_rgb,
            cp_wave: f.cp_wave,
            alpha: (if calm_empty { 0.85 } else { 1.0 }) * fm_vis * day_boost,
        });

        // 2. Vertical optical needle + aura (suppressed on empty USB drive or unavailable FM)
        if !calm_empty {
            self.ribbons.push_gaussian_aura(
                f.audio.fm_needle_x,
                266.0,
                80.0,
                52.0,
                [
                    (f.col_a[0] + 0.24).min(1.0),
                    (f.col_a[1] + 0.24).min(1.0),
                    (f.col_a[2] + 0.24).min(1.0),
                    (0.14 + 0.14 * f.audio.fm_fine_w) * fm_vis * day_boost,
                ],
            );
            self.ribbons.push_gradient_rect(
                f.audio.fm_needle_x - 1.2,
                204.0,
                f.audio.fm_needle_x + 1.2,
                266.0,
                [fm_rgb[0], fm_rgb[1], fm_rgb[2], 0.0],
                [
                    fm_rgb[0],
                    fm_rgb[1],
                    fm_rgb[2],
                    (0.78 + 0.22 * f.audio.fm_fine_w) * fm_vis * day_boost,
                ],
            );
            self.ribbons.push_gradient_rect(
                f.audio.fm_needle_x - 1.2,
                266.0,
                f.audio.fm_needle_x + 1.2,
                328.0,
                [
                    fm_rgb[0],
                    fm_rgb[1],
                    fm_rgb[2],
                    (0.78 + 0.22 * f.audio.fm_fine_w) * fm_vis * day_boost,
                ],
                [fm_rgb[0], fm_rgb[1], fm_rgb[2], 0.0],
            );
        }

        (live_amp, fm_rgb)
    }
}
