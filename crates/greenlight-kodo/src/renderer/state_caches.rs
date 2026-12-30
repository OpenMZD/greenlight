//! Cohesive private cache & warmup sub-states owned by `KodoRenderer`.

use super::resources::{BackdropCacheKey, CarPlayBlurStage};
use crate::state::{KodoFrameState, Screen};

/// Previous-frame UI scroll/animation sample for motion-gated mist throttling & deferred warmup.
#[derive(Clone, Copy)]
struct ScrollSample {
    home_scroll: f32,
    set_scroll_y: f32,
    cat_x: f32,
    row_screen_y: f32,
    dev_pos_s: f32,
    slider_norm: f32,
}

impl ScrollSample {
    fn from_frame(f: &KodoFrameState) -> Self {
        Self {
            home_scroll: f.home_scroll,
            set_scroll_y: f.set_scroll_y,
            cat_x: f.cat_x,
            row_screen_y: f.row_screen_y,
            dev_pos_s: f.pairing.dev_pos_s,
            slider_norm: f.slider_norm,
        }
    }
}

/// Per-frame motion summary computed once at frame entry.
#[derive(Clone, Copy)]
pub(super) struct FrameMotion {
    pub(super) active_scroll: bool,
    pub(super) native_motion_active: bool,
    pub(super) modal_animating: bool,
}

/// Deferred shader/FBO/VBO warmup state and settle-window motion gate.
pub(super) struct WarmupState {
    pub(super) profile_init: bool,
    pub(super) all_warmed: bool,
    pub(super) deferred_warm_allowed: bool,
    pub(super) vehicle_3d_warm_allowed: bool,
    pub(super) vbo_ring_warmed_slots: u8,
    pub(super) predraw_warmed_mask: u8,
    pub(super) ext_nv12_warmed_mask: u8,
    wake_settle_hold_frames: u8,
    scroll_settle_hold_frames: u8,
    prev_scroll_sample: Option<ScrollSample>,
}

impl WarmupState {
    pub(super) fn new(profile_init: bool) -> Self {
        Self {
            profile_init,
            all_warmed: false,
            deferred_warm_allowed: true,
            vehicle_3d_warm_allowed: false,
            vbo_ring_warmed_slots: 0,
            predraw_warmed_mask: 0,
            ext_nv12_warmed_mask: 0,
            wake_settle_hold_frames: 0,
            scroll_settle_hold_frames: 0,
            prev_scroll_sample: None,
        }
    }

    /// Sample frame scroll/animation deltas and update `deferred_warm_allowed` settle windows.
    pub(super) fn sample_motion_and_update_gate(&mut self, f: &KodoFrameState) -> FrameMotion {
        let cur = ScrollSample::from_frame(f);
        let prev = self.prev_scroll_sample.unwrap_or(cur);
        self.prev_scroll_sample = Some(cur);

        let home_scroll_active = f.screen == Screen::Home
            && ((f.home_scroll - f.home_scroll.round()).abs() > 0.005
                || f.home_scroll_vel.abs() > 0.05
                || (f.home_scroll - prev.home_scroll).abs() > 0.001
                || (f.pairing.dev_pos_s - prev.dev_pos_s).abs() > 0.002);
        let settings_scroll_active = f.screen == Screen::Settings
            && ((f.set_scroll_y - prev.set_scroll_y).abs() > 0.05
                || (f.cat_x - prev.cat_x).abs() > 0.05
                || (f.row_screen_y - prev.row_screen_y).abs() > 0.05);
        let native_screen_transition = f.cam_vel.abs() > 0.01
            || f.screen_w.iter().any(|&w| w > 0.005 && w < 0.995)
            || (f.maps_w > 0.005 && f.maps_w < 0.995)
            || (f.standby_w > 0.005 && f.standby_w < 0.995);
        let settings_micro_animating = f.screen == Screen::Settings
            && ((f.rail_act > 0.005 && f.rail_act < 0.995)
                || (f.adjust_w > 0.005 && f.adjust_w < 0.995)
                || (f.takeover_w > 0.005 && f.takeover_w < 0.995)
                || (f.phone_expand_s > 0.005 && f.phone_expand_s < 0.995)
                || (f.phone_inline_action_s > 0.005 && f.phone_inline_action_s < 0.995)
                || f.set_sub_dir != 0
                || (f.subpage_w > 0.005 && f.subpage_w < 0.995)
                || (f.slider_norm - prev.slider_norm).abs() > 0.002);
        let home_micro_animating = f.screen == Screen::Home
            && ((f.pairing.dive_s.abs() > 0.005 && (f.pairing.dive_s - 1.0).abs() > 0.005)
                || (f.pairing.morph_s > 0.005 && f.pairing.morph_s < 0.995));
        let fm_micro_animating = f.screen == Screen::Fm
            && ((f.audio.fm_fine_w > 0.005 && f.audio.fm_fine_w < 0.995)
                || (f.audio.usb_w > 0.005 && f.audio.usb_w < 0.995));

        let active_scroll = home_scroll_active || settings_scroll_active;
        let native_motion_active = native_screen_transition
            || settings_micro_animating
            || home_micro_animating
            || fm_micro_animating;
        let modal_animating =
            f.confirm.active.is_some() || f.confirm.visual.is_some() || f.confirm.w > 0.005;
        let any_motion_for_warm = active_scroll || native_motion_active || modal_animating;

        const WAKE_SETTLE_HOLD_FRAMES: u8 = 2;
        const SCROLL_SETTLE_HOLD_FRAMES: u8 = 12;
        let vol_visible_now =
            f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015;
        let in_rev_now = f.screen == Screen::Reverse
            || f.reverse.w > 0.001
            || f.reverse.exit_phase != crate::state::ReverseExitPhase::Idle;
        let settled_stealth_dark = !f.awake
            && f.wake <= 0.001
            && f.carplay.w <= 0.001
            && !in_rev_now
            && !vol_visible_now
            && !modal_animating;
        let boot_veil_inactive = f.boot_veil.phase == crate::state::BootVeilPhase::Inactive;
        let settled_home_for_warm = f.screen == Screen::Home
            && boot_veil_inactive
            && f.screen_w[0] >= 0.99
            && f.carplay.w <= 0.005
            && f.pairing.dive_s.abs() <= 0.005
            && f.pairing.morph_s <= 0.005
            && !f.pairing.horizon.is_device_horizon_open()
            && !f.pairing.horizon.is_pairing_open()
            && !any_motion_for_warm;
        let settled_cp_for_warm = f.screen == Screen::CarPlay
            && boot_veil_inactive
            && f.carplay.w >= 0.995
            && f.carplay.unblur >= 0.999
            && f.carplay.enter_from.is_none()
            && !modal_animating;
        let settled_boot_veil_for_warm = f.boot_veil.phase == crate::state::BootVeilPhase::Active
            && f.boot_veil.elapsed_s >= crate::state::BOOT_VEIL_REVEAL_FADE_SECS
            && !in_rev_now
            && !vol_visible_now
            && !modal_animating;
        let settled_reverse_for_warm = f.screen == Screen::Reverse
            && f.awake
            && f.wake >= 0.999
            && f.reverse.exit_phase == crate::state::ReverseExitPhase::Idle
            && !vol_visible_now
            && !modal_animating
            && ((f.reverse.camera.is_live() && f.reverse.video_alpha >= 0.999)
                || f.reverse.camera.is_unavailable());
        let calm_settled_frame = !vol_visible_now
            && ((!in_rev_now
                && (settled_home_for_warm || settled_cp_for_warm || settled_boot_veil_for_warm))
                || settled_reverse_for_warm);

        if any_motion_for_warm && !settled_cp_for_warm && !settled_reverse_for_warm {
            self.scroll_settle_hold_frames = SCROLL_SETTLE_HOLD_FRAMES;
        }
        if settled_stealth_dark {
            self.wake_settle_hold_frames = 0;
            self.scroll_settle_hold_frames = 0;
            self.deferred_warm_allowed = true;
        } else if f.wake < 0.999 || (f.screen_curtain > 0.001 && f.screen_curtain < 0.999) {
            self.wake_settle_hold_frames = WAKE_SETTLE_HOLD_FRAMES;
            self.deferred_warm_allowed = false;
        } else if calm_settled_frame {
            self.wake_settle_hold_frames = self.wake_settle_hold_frames.saturating_sub(1);
            self.scroll_settle_hold_frames = self.scroll_settle_hold_frames.saturating_sub(1);
            self.deferred_warm_allowed =
                self.wake_settle_hold_frames == 0 && self.scroll_settle_hold_frames == 0;
        } else {
            self.deferred_warm_allowed = false;
        }

        // Post-reveal 3D vehicle prewarm gate: strictly blocked during Boot Veil (including both
        // Stage A veil fade and Stage B CarPlay/Home reveal), cold-boot First Breath reveal,
        // FMVSS 111 Reverse, active scroll, or non-depth16 hosts.
        self.vehicle_3d_warm_allowed = self.deferred_warm_allowed
            && f.vehicle_3d.has_depth_buffer
            && !in_rev_now
            && boot_veil_inactive
            && f.screen != Screen::Reverse
            && (settled_home_for_warm || settled_cp_for_warm || settled_stealth_dark);

        FrameMotion {
            active_scroll,
            native_motion_active,
            modal_animating,
        }
    }
}

/// Home CarPlay bokeh cache and pre-composited `160x96` backdrop cache key.
pub(super) struct CarPlayBlurState {
    pub(super) stage: CarPlayBlurStage,
    pub(super) valid: bool,
    pub(super) retained: bool,
    pub(super) dirty: bool,
    pub(super) vib_q: i32,
    pub(super) blur_b_gen: u64,
    pub(super) backdrop_cache: Option<BackdropCacheKey>,
}

impl CarPlayBlurState {
    pub(super) fn new() -> Self {
        Self {
            stage: CarPlayBlurStage::Empty,
            valid: false,
            retained: false,
            dirty: false,
            vib_q: -1,
            blur_b_gen: 0,
            backdrop_cache: None,
        }
    }

    #[inline]
    pub(super) fn invalidate_for_new_frame(&mut self) {
        self.valid = false;
        self.stage = CarPlayBlurStage::Empty;
        self.retained = false;
        self.dirty = true;
    }

    #[inline]
    pub(super) fn clear_cached_blur(&mut self) {
        self.valid = false;
        self.stage = CarPlayBlurStage::Empty;
        self.retained = false;
    }

    #[inline]
    pub(super) fn bump_blur_b_gen(&mut self) {
        self.blur_b_gen = self.blur_b_gen.wrapping_add(1);
        self.backdrop_cache = None;
    }
}

/// 1-shot Kawase guards ensuring at most one blur capture per Reverse entry/exit transition.
pub(super) struct ReverseBlurState {
    pub(super) entry_captured: bool,
    pub(super) exit_captured: bool,
    pub(super) holds_reverse: bool,
}

impl ReverseBlurState {
    pub(super) fn new() -> Self {
        Self {
            entry_captured: false,
            exit_captured: false,
            holds_reverse: false,
        }
    }
}

/// Quarter-resolution atmospheric mist validity, throttle cadence, and post-boot fade state.
pub(super) struct MistCacheState {
    pub(super) valid: bool,
    pub(super) last_veil_exiting: bool,
    pub(super) generation: u64,
    pub(super) fade: f32,
    pub(super) frame_skip: u8,
    pub(super) last_day_w: f32,
    pub(super) last_col_a: [f32; 3],
    pub(super) last_col_b: [f32; 3],
    pub(super) last_set_w: f32,
    pub(super) last_eff_wake: f32,
    pub(super) last_screen: Option<Screen>,
}

impl MistCacheState {
    pub(super) fn new() -> Self {
        Self {
            valid: false,
            last_veil_exiting: false,
            generation: 0,
            fade: 0.0,
            frame_skip: 0,
            last_day_w: -1.0,
            last_col_a: [-1.0; 3],
            last_col_b: [-1.0; 3],
            last_set_w: -1.0,
            last_eff_wake: -1.0,
            last_screen: None,
        }
    }

    /// Compute the effective `uWake` luminance multiplier uploaded to `MIST_FRAG`.
    #[inline]
    pub(super) fn effective_wake(&self, f: &KodoFrameState) -> f32 {
        let veil_home_reveal = if f.boot_veil.phase == crate::state::BootVeilPhase::ExitingToHome
            && f.boot_veil.alpha > 0.002
        {
            (1.0 - f.boot_veil.alpha).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let curtain_vis = (1.0 - f.screen_curtain.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let stage1_wake = if f.awake {
            let s1 = crate::state::ease_out_cubic_01(f.wake_reveal_u / 0.50) * veil_home_reveal;
            if s1 <= 0.001 { 0.0 } else { 0.18 + 0.82 * s1 }
        } else {
            f.wake
        } * curtain_vis;
        if self.fade < 0.999 {
            stage1_wake * (0.18 + 0.82 * self.fade.clamp(0.0, 1.0))
        } else {
            stage1_wake
        }
    }

    /// True when periodic `fbo_mist` regeneration should pause while 3D SSAA vehicle rendering
    /// is active (settled Home Stop 3, Home <-> Vehicle glides, i-ELOOP, Maintenance presets and
    /// 60 Hz touch orbit) so Vivante GC2000 reuses the existing obsidian mist texture at 0 ms cost.
    ///
    /// Returns `false` whenever any visual mist uniform (`col_a`, `col_b`, `screen_w[1]`, `day_w`,
    /// or `effective_wake` including cold-boot `fade` and Boot Veil exit) has not yet converged
    /// within `0.005` of the last rendered `fbo_mist` pass, guaranteeing cross-app jumps,
    /// non-Stop-3 Home jumps, TonePreset changes, day/night shifts, and cold-boot/veil fades all
    /// converge cleanly before freezing.
    #[inline]
    pub(super) fn should_freeze_for_vehicle_3d(
        &self,
        f: &KodoFrameState,
        active_scroll: bool,
        prev_veil_exiting: bool,
    ) -> bool {
        let vehicle_3d_active = f.vehicle_3d.has_depth_buffer
            && f.screen != Screen::Reverse
            && f.reverse.w <= 0.001
            && f.vehicle_3d.car_alpha > 0.005;
        if !vehicle_3d_active || !self.valid {
            return false;
        }
        let in_freeze_phase = f.screen == Screen::Vehicle
            || f.vehicle_3d.ghost < 0.995
            || (f.screen == Screen::Home && !active_scroll);
        if !in_freeze_phase {
            return false;
        }
        let veil_exiting_home = f.boot_veil.phase == crate::state::BootVeilPhase::ExitingToHome
            && f.boot_veil.alpha > 0.002;
        if veil_exiting_home || prev_veil_exiting {
            return false;
        }
        let cur_eff_wake = self.effective_wake(f);
        let wake_settled = cur_eff_wake >= 0.995
            && (cur_eff_wake - self.last_eff_wake).abs() <= 0.005
            && f.wake >= 0.999
            && f.screen_curtain <= 0.001;
        let day_settled = (f.day_w - self.last_day_w).abs() <= 0.005;
        let set_w_settled = (f.screen_w[1] - self.last_set_w).abs() <= 0.005;
        let col_settled = (0..3).all(|k| {
            (f.col_a[k] - self.last_col_a[k]).abs() <= 0.005
                && (f.col_b[k] - self.last_col_b[k]).abs() <= 0.005
        });
        wake_settled && day_settled && set_w_settled && col_settled
    }
}

/// Transient 1-pass K1 frosted right-wing cache in `fbo_blur_a` for Volume HUD.
pub(super) struct VolFrostState {
    pub(super) valid: bool,
    pub(super) skip: u8,
}

impl VolFrostState {
    pub(super) fn new() -> Self {
        Self {
            valid: false,
            skip: 0,
        }
    }

    #[inline]
    pub(super) fn invalidate(&mut self) {
        self.valid = false;
        self.skip = 0;
    }
}
