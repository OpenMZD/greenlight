//! Sculpted Right Crescent Volume HUD timeline, stream latching, and daylight pearl hysteresis.

use super::super::touch::DragMode;
use super::super::{
    AudioStream, KodoEngine, Screen, VOL_ENTER_SECS, VOL_EXIT_SECS, VOL_HOLD_ACTIVE_SECS,
    VOL_HOLD_MUTED_SECS, VOL_PEARL_OFF_LUMA, VOL_PEARL_ON_LUMA, VolHudPhase, ease_out_cubic_01,
    get_vol_stream_colors,
};

impl KodoEngine {
    /// Concept #7 Sculpted Right Crescent Volume HUD choreography:
    /// 280 ms Kodo Crescent Ignition -> 1.8 s / 2.0 s Hold -> 320 ms Kodo Eclipse Retract.
    pub(super) fn step_volume_hud(&mut self, dt: f32) {
        let vol_dragging = self.drag.is_some_and(|d| d.mode == DragMode::Vol);
        if !self.sleep.is_awake() && self.vol.phase != VolHudPhase::Hidden {
            if self.vol.phase != VolHudPhase::Exiting {
                let cur_vis = self.effective_vol_alpha();
                self.vol.phase = VolHudPhase::Exiting;
                self.vol.anim_t = (1.0 - cur_vis).clamp(0.0, 1.0);
            }
            self.vol.timer = 0.0;
        }
        match self.vol.phase {
            VolHudPhase::Hidden => {
                self.vol.anim_t = 0.0;
                self.vol.latched_stream = None;
                self.vol.hud_stream = None;
                self.vol.hud_display = None;
            }
            VolHudPhase::Entering => {
                self.vol.anim_t = (self.vol.anim_t + dt / VOL_ENTER_SECS).min(1.0);
                if self.vol.anim_t >= 1.0 {
                    self.vol.phase = VolHudPhase::Shown;
                    self.vol.anim_t = 1.0;
                }
            }
            VolHudPhase::Shown => {
                self.vol.anim_t = 1.0;
                if !vol_dragging {
                    self.vol.timer = (self.vol.timer - dt).max(0.0);
                    if self.vol.timer <= 0.0 {
                        self.vol.phase = VolHudPhase::Exiting;
                        self.vol.anim_t = 0.0;
                    }
                }
            }
            VolHudPhase::Exiting => {
                self.vol.anim_t = (self.vol.anim_t + dt / VOL_EXIT_SECS).min(1.0);
                if self.vol.anim_t >= 1.0 {
                    self.vol.phase = VolHudPhase::Hidden;
                    self.vol.anim_t = 0.0;
                    self.vol.latched_stream = None;
                    self.vol.hud_stream = None;
                    self.vol.hud_display = None;
                    // Once fully hidden, snap springs cleanly to the live background cache.
                    let idle_stream = self.current_vol_hud_stream();
                    let idle_norm = self.current_vol_remembered_norm(idle_stream);
                    let idle_muted = idle_stream == AudioStream::Music
                        && (self.vol.music_muted || self.vol.music == 0);
                    self.springs.vol_norm.snap(idle_norm);
                    self.springs
                        .vol_mute_s
                        .snap(if idle_muted { 1.0 } else { 0.0 });
                }
            }
        }

        let cur_vol_stream = self.current_vol_hud_stream();
        let is_cur_muted = self.current_vol_hud_muted(cur_vol_stream);
        let remembered_norm = self.current_vol_hud_remembered_norm(cur_vol_stream);
        let v_cols = get_vol_stream_colors(cur_vol_stream);
        let eff_vol_alpha = self.effective_vol_alpha();

        self.springs.vol_alpha.snap(eff_vol_alpha);
        self.springs.vol_norm.target = remembered_norm;
        self.springs.vol_mute_s.target = if is_cur_muted { 1.0 } else { 0.0 };
        self.springs.vol_energy.target = (self.springs.vol_energy.target - dt * 2.5).max(0.0);
        self.springs.vol_wave_pulse.target *= (-dt * 4.8).exp();
        self.springs.vol_label_w.target = 0.0;
        self.springs.vol_cr.target = v_cols[0];
        self.springs.vol_cg.target = v_cols[1];
        self.springs.vol_cb.target = v_cols[2];
        self.vol.impulse = (self.vol.impulse - dt * 3.0).max(0.0);
        self.update_vol_pearl_target();
    }

    /// Unified Concept #7 visibility scalar (`0.0` hidden, `easeOutCubic(t)` entering, `1.0` shown, `1-t` exiting).
    #[inline]
    pub(crate) fn effective_vol_alpha(&self) -> f32 {
        match self.vol.phase {
            VolHudPhase::Hidden => 0.0,
            VolHudPhase::Entering => ease_out_cubic_01(self.vol.anim_t),
            VolHudPhase::Shown => 1.0,
            VolHudPhase::Exiting => (1.0 - self.vol.anim_t).clamp(0.0, 1.0),
        }
    }

    /// Active stream rendered on the Concept #7 Volume HUD.
    #[inline]
    pub(crate) fn current_vol_hud_stream(&self) -> AudioStream {
        self.vol
            .hud_stream
            .or(self.vol.latched_stream)
            .unwrap_or(self.vol.active_stream)
    }

    /// Remembered non-muted volume fraction (`0.0..=1.0`) for `stream` (preserves pre-mute Music level
    /// so Concept #7 renders the muted crimson ghost arc and anchors Ignition/Retract at live level).
    #[inline]
    pub(crate) fn current_vol_remembered_norm(&self, stream: AudioStream) -> f32 {
        let level = if stream == AudioStream::Music && self.vol.music_muted && self.vol.music == 0 {
            self.vol.remembered_music
        } else {
            self.stream_volume(stream)
        };
        (level.min(40) as f32) / 40.0
    }

    #[inline]
    pub(crate) fn current_vol_hud_level(&self, stream: AudioStream) -> u8 {
        if self.vol.phase != VolHudPhase::Hidden
            && let Some(disp) = self.vol.hud_display
        {
            return disp.level;
        }
        self.stream_volume(stream)
    }

    #[inline]
    pub(crate) fn current_vol_hud_remembered_norm(&self, stream: AudioStream) -> f32 {
        if self.vol.phase != VolHudPhase::Hidden
            && let Some(disp) = self.vol.hud_display
        {
            return disp.remembered_norm;
        }
        self.current_vol_remembered_norm(stream)
    }

    #[inline]
    pub(crate) fn current_vol_hud_muted(&self, stream: AudioStream) -> bool {
        if self.vol.phase != VolHudPhase::Hidden
            && let Some(disp) = self.vol.hud_display
        {
            return disp.muted;
        }
        stream == AudioStream::Music && (self.vol.music_muted || self.vol.music == 0)
    }

    /// Trigger Concept #7 Kodo Crescent Ignition (280 ms) or seamless mid-retract reversal.
    pub(crate) fn wake_vol_hud(&mut self, dir: i32, muted: bool) {
        self.vol.timer = if muted {
            VOL_HOLD_MUTED_SECS
        } else {
            VOL_HOLD_ACTIVE_SECS
        };
        self.vol.impulse = 1.0;
        self.springs.vol_energy.target = 1.0;
        if dir != 0 {
            self.springs.vol_wave_pulse.target = if dir > 0 { 1.0 } else { -1.0 };
        }
        match self.vol.phase {
            VolHudPhase::Hidden => {
                self.vol.phase = VolHudPhase::Entering;
                self.vol.anim_t = 0.0;
            }
            VolHudPhase::Exiting => {
                self.vol.phase = VolHudPhase::Entering;
                self.vol.anim_t = (1.0 - self.vol.anim_t).clamp(0.0, 1.0);
            }
            VolHudPhase::Entering | VolHudPhase::Shown => {}
        }
    }

    /// Hysteretic Auto Daylight Pearl (`>=168`) <-> Night Smoked (`<=132`) target on video views;
    /// native dark Kodo views remain serene Night Smoked (`pearl_w -> 0.0`).
    pub(crate) fn update_vol_pearl_target(&mut self) {
        let on_video_screen = matches!(self.screen, Screen::CarPlay | Screen::Reverse);
        if !on_video_screen {
            self.vol.pearl_active = false;
        } else if let Some(y) = self.vol.right_edge_luma {
            if y >= VOL_PEARL_ON_LUMA {
                self.vol.pearl_active = true;
            } else if y <= VOL_PEARL_OFF_LUMA {
                self.vol.pearl_active = false;
            }
        } else {
            self.vol.pearl_active = false;
        }
        let target = if self.vol.pearl_active { 1.0 } else { 0.0 };
        self.springs.vol_pearl_w.target = target;
        if self.vol.phase == VolHudPhase::Hidden {
            self.springs.vol_pearl_w.snap(target);
        }
    }
}
