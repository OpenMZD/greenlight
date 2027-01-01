//! FMVSS 111 Reverse single-pass pipeline and early obsidian overlay paths (LifecycleOp,
//! Sculpted Mazda Crest Boot Veil, and cold CarPlay IDR dark hold).

use super::KodoRenderer;
use super::resources::ORTHO_800X480;
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::gl::GLuint;
use crate::state::{KodoEngine, KodoFrameState, LifecycleOpState, ReverseExitPhase, Screen};
use crate::tokens::{FONT_CAPTION, FONT_HEADING, RGB_TEXT_SUB, RGB_WHITE, SCREEN_CENTER_X, rgba};

/// Visual rendering mode for the FMVSS 111 Reverse screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ReverseVisualMode {
    /// Camera video is locked and fading in (`0.0 < alpha < 1.0`) or fully settled (`alpha >= 0.999`).
    LiveVideo { alpha: f32 },
    /// OEM camera is warming up (`<= 1.5 s`): hold outgoing view or pure `#000000` obsidian.
    WarmingUpBlack,
    /// Signal unavailable (`> 1.5 s` timeout or capture process absent/dead): pure `#000000`
    /// obsidian + calm `"Camera Signal Unavailable / Check surroundings directly"` notice.
    SignalUnavailable,
}

#[inline]
pub(super) fn reverse_visual_mode(f: &KodoFrameState) -> ReverseVisualMode {
    if f.reverse.camera.is_live() {
        let alpha = f.reverse.video_alpha.clamp(0.0, 1.0);
        if alpha > 0.001 {
            ReverseVisualMode::LiveVideo { alpha }
        } else {
            ReverseVisualMode::WarmingUpBlack
        }
    } else if f.reverse.camera.is_unavailable() || !f.reverse.camera.is_warming_up() {
        ReverseVisualMode::SignalUnavailable
    } else {
        ReverseVisualMode::WarmingUpBlack
    }
}

impl KodoRenderer {
    /// Reconcile Reverse entry/exit blur guards and render Reverse if it owns the entire frame.
    /// Returns `true` when the frame has been completely rendered (caller should return early).
    pub(super) fn try_render_reverse_pipeline(
        &mut self,
        f: &KodoFrameState,
        target_fbo: GLuint,
        rev_mode: Option<ReverseVisualMode>,
    ) -> bool {
        let in_reverse_screen = rev_mode.is_some();
        if !in_reverse_screen {
            self.rev_blur.entry_captured = false;
        }
        if f.reverse.exit_phase == ReverseExitPhase::Idle {
            self.rev_blur.exit_captured = false;
            if self.rev_blur.holds_reverse {
                // Reverse exit finished: clear `fbo_blur_b` VRAM (`80x48`, `< 0.02 ms`) so zero
                // stale backup-camera pixels can ever leak as CarPlay Home bokeh.
                self.clear_blur_b_to_black(target_fbo);
                self.rev_blur.holds_reverse = false;
                self.cp_blur.clear_cached_blur();
                self.cp_blur.bump_blur_b_gen();
            }
        }

        if let Some(mode) = rev_mode {
            match mode {
                ReverseVisualMode::LiveVideo { alpha } => {
                    self.render_reverse_live_video(f, target_fbo, alpha);
                    return true;
                }
                ReverseVisualMode::SignalUnavailable => {
                    self.render_reverse_signal_unavailable(f, target_fbo);
                    return true;
                }
                ReverseVisualMode::WarmingUpBlack => {
                    if f.reverse.cold_boot || f.reverse.camera.hold_black_during_warmup() {
                        self.clear_target_rgb(target_fbo, 0.0, 0.0, 0.0);
                        if f.volume.phase != crate::state::VolHudPhase::Hidden
                            || f.volume.alpha > 0.015
                        {
                            self.draw_volume_layer(f, false);
                        }
                        return true;
                    }
                    // Stay crisp and unblurred on outgoing view while ADV7182 warms up.
                }
            }
        }

        // Single-phase seamless Reverse Exit: capture 1-shot Reverse snapshot once on Frame 0.
        if !in_reverse_screen
            && f.reverse.exit_phase != ReverseExitPhase::Idle
            && !self.rev_blur.exit_captured
        {
            self.rev_blur.exit_captured = true;
            let rev_2d = self.textures.active_reverse();
            let (rev_src, rev_ext) = self.textures.external_reverse.unwrap_or((rev_2d, false));
            self.run_kawase_2pass(rev_src, rev_ext, rev_2d, 1.0, 0.0);
            self.cp_blur.clear_cached_blur();
            self.rev_blur.holds_reverse = true;
            self.cp_blur.bump_blur_b_gen();
            self.last_stats.kawase_ran = true;
        }

        // Reverse Exit `HoldingCarPlay`: smoothly soften Reverse (120 ms cubic S-curve, 1.00x)
        // while awaiting iOS's fresh CarPlay IDR, falling back to `1.0` (`fbo_blur_b`) once the
        // live camera texture is released or detached.
        if !in_reverse_screen && f.reverse.exit_phase == ReverseExitPhase::HoldingCarPlay {
            #[cfg(test)]
            {
                self.last_stats.probe.reverse_exit_zoom = Some(1.0);
            }
            let bm = if self.textures.has_live_reverse() {
                f.reverse.exit_progress.clamp(0.0, 1.0)
            } else {
                1.0
            };
            self.draw_reverse_single_pass(target_fbo, bm, 1.0, 0.0);
            if f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015 {
                self.draw_volume_layer(f, true);
            }
            return true;
        }

        false
    }

    fn render_reverse_live_video(&mut self, f: &KodoFrameState, target_fbo: GLuint, alpha: f32) {
        let vol_on = f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015;
        if alpha < 0.999 {
            let frame0_ext_cp_kawase = self.capture_reverse_entry_blur_if_needed(f, target_fbo);
            let blur_mix = if frame0_ext_cp_kawase {
                1.0
            } else {
                (1.0 - alpha).clamp(0.0, 1.0)
            };
            let rev_zoom = 1.0 + 0.04 * blur_mix;
            self.draw_reverse_single_pass(target_fbo, blur_mix, rev_zoom, 0.0);
            if vol_on {
                self.draw_volume_layer(f, false);
            }
            return;
        }

        // Settled LiveVideo (alpha >= 0.999): 1-pass unobstructed FMVSS 111 fast path.
        self.rev_blur.entry_captured = true;
        if vol_on {
            if !self.vol_frost.valid || self.vol_frost.skip == 0 {
                let rev_2d = self.textures.active_reverse();
                let (rev_src, rev_ext) = self.textures.external_reverse.unwrap_or((rev_2d, false));
                self.run_vol_wing_frost(rev_src, rev_ext, rev_2d);
                self.vol_frost.skip = 1;
            } else {
                self.vol_frost.skip = self.vol_frost.skip.saturating_sub(1);
            }
        } else {
            self.vol_frost.invalidate();
        }
        self.draw_reverse_single_pass(target_fbo, 0.0, 1.0, 0.0);
        if vol_on {
            self.draw_volume_layer(f, true);
        }
    }

    fn capture_reverse_entry_blur_if_needed(
        &mut self,
        f: &KodoFrameState,
        target_fbo: GLuint,
    ) -> bool {
        if self.rev_blur.entry_captured {
            return false;
        }
        self.rev_blur.entry_captured = true;
        let outgoing_matches_cp_blur = f.prev_screen == Screen::CarPlay
            || (f.prev_screen == Screen::Home && f.carplay.live && f.carplay.bg_vis >= 0.5);
        let already_has_blur = outgoing_matches_cp_blur
            && !self.cp_blur.dirty
            && (self.cp_blur.valid || self.cp_blur.retained)
            && !self.rev_blur.holds_reverse;
        if already_has_blur {
            return false;
        }

        let mut frame0_ext_cp_kawase = false;
        if self.has_sharp_carplay_surface() && outgoing_matches_cp_blur {
            let (src_tex, is_ext) = self
                .textures
                .external_carplay
                .unwrap_or((self.textures.carplay, false));
            frame0_ext_cp_kawase = is_ext;
            self.run_kawase_2pass(src_tex, is_ext, self.textures.carplay, 1.10, 0.0);
            self.last_stats.kawase_ran = true;
        } else if f.boot_veil.phase == crate::state::BootVeilPhase::Active {
            self.clear_blur_b_to_black(target_fbo);
        } else if self.is_mist_composite_ready() {
            if !self.mist_state.valid {
                self.run_mist_pass(f);
            }
            if let Some(m) = self.fbos.mist.get() {
                self.run_kawase_2pass(m.tex, false, m.tex, 1.0, 0.0);
                self.last_stats.kawase_ran = true;
            }
        } else {
            self.run_kawase_2pass(
                self.textures.carplay,
                false,
                self.textures.carplay,
                1.0,
                0.0,
            );
            self.last_stats.kawase_ran = true;
        }
        self.cp_blur.clear_cached_blur();
        self.rev_blur.holds_reverse = false;
        frame0_ext_cp_kawase
    }

    fn render_reverse_signal_unavailable(&mut self, f: &KodoFrameState, target_fbo: GLuint) {
        self.clear_target_rgb(target_fbo, 0.0, 0.0, 0.0);
        self.ribbons.clear();
        self.text.clear();
        self.text.push_text(
            "Camera Signal Unavailable",
            SCREEN_CENTER_X,
            220.0,
            FontWeight::Medium,
            FONT_HEADING,
            TextAlign::Center,
            rgba(RGB_WHITE, 0.96),
        );
        self.text.push_text(
            "Check surroundings directly",
            SCREEN_CENTER_X,
            266.0,
            FontWeight::Regular,
            FONT_CAPTION,
            TextAlign::Center,
            rgba(RGB_TEXT_SUB, 0.90),
        );
        self.flush_text(&ORTHO_800X480, false);
        if f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015 {
            self.draw_volume_layer(f, false);
        }
    }

    /// Render early pure-obsidian overlays (`LifecycleOp`, `BootVeil`, or waiting dark CarPlay IDR).
    /// Returns `true` when the frame has been completely rendered.
    pub(super) fn try_render_early_obsidian_overlays(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        target_fbo: GLuint,
        rev_mode: Option<ReverseVisualMode>,
    ) -> bool {
        let in_reverse_screen = rev_mode.is_some();

        // PASS 8c: Pure-obsidian LifecycleOp screen
        if !in_reverse_screen && !matches!(f.lifecycle_op_visible, LifecycleOpState::Idle) {
            self.clear_target_rgb(target_fbo, 0.0, 0.0, 0.0);
            let day_boost = 1.0 + 0.25 * f.day_w;
            self.draw_lifecycle_op_overlay(f, day_boost);
            if (f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015)
                && f.wake_text > 0.015
            {
                self.draw_volume_layer(f, false);
            }
            if f.night_scrim_alpha > 0.002 {
                self.draw_night_scrim(f.night_scrim_alpha, false);
            }
            return true;
        }

        // PASS 8d: Sculpted Mazda Crest Boot Veil (`Active` or Stage A `ExitingToCarPlay`)
        let boot_veil_obsidian_frame = matches!(
            f.boot_veil.phase,
            crate::state::BootVeilPhase::Active | crate::state::BootVeilPhase::ExitingToCarPlay
        ) && f.confirm.active.is_none()
            && f.confirm.visual.is_none()
            && (!in_reverse_screen
                || (matches!(rev_mode, Some(ReverseVisualMode::WarmingUpBlack))
                    && !f.reverse.cold_boot
                    && !f.reverse.camera.hold_black_during_warmup()));
        if boot_veil_obsidian_frame {
            let rev_dissolve_to_veil = !in_reverse_screen
                && f.boot_veil.phase == crate::state::BootVeilPhase::Active
                && f.reverse.exit_phase == ReverseExitPhase::DissolvingToNative;
            let (veil_a, veil_sc) = if rev_dissolve_to_veil {
                let rev_d = (1.0 - f.reverse.exit_progress.clamp(0.0, 1.0)).clamp(0.0, 1.0);
                #[cfg(test)]
                {
                    self.last_stats.probe.reverse_exit_zoom = Some(1.0);
                }
                self.draw_reverse_single_pass(target_fbo, 1.0, 1.0, 1.0 - rev_d);
                ((1.0 - rev_d).clamp(0.0, 1.0), 1.0)
            } else {
                self.clear_target_rgb(target_fbo, 0.0, 0.0, 0.0);
                (f.boot_veil.alpha, f.boot_veil.scale)
            };
            self.draw_boot_veil_layer(engine, f, veil_a, veil_sc);
            if f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015 {
                self.draw_volume_layer(f, false);
            }
            if !in_reverse_screen && f.night_scrim_alpha > 0.002 && f.reverse.w <= 0.001 {
                self.draw_night_scrim(f.night_scrim_alpha, true);
            }
            return true;
        }

        // Holding pure `#000000` obsidian while waiting for first live CarPlay IDR
        let waiting_dark_cp_idr = !in_reverse_screen
            && f.screen == Screen::CarPlay
            && f.carplay.enter_from_boot_veil
            && !f.carplay.video_ready
            && f.confirm.active.is_none()
            && f.confirm.visual.is_none()
            && f.reverse.exit_phase == ReverseExitPhase::Idle;
        if waiting_dark_cp_idr {
            self.clear_target_rgb(target_fbo, 0.0, 0.0, 0.0);
            if f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015 {
                self.draw_volume_layer(f, false);
            }
            return true;
        }

        false
    }
}
