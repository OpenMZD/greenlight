//! 100% iOS-grade direct-manipulation touch parity engine for Kodo Obsidian v1.3.
//!
//! - 1:1 live drag tracking on Home Horizon, Settings Valley, inline Settings sliders,
//!   FM/USB woven silk wave, and active right-crescent Volume HUD.
//! - Sliding-window velocity estimation + inertial flick projection + spring momentum handoff.
//! - Mid-glide touch catch on `TouchEventKind::Down`.
//! - Apple `UIScrollView` rubber-band overscroll (`rubber_band`).
//! - 100% tap parity across every screen and single `navigate_back()` SSOT for `<`.
//! - FMVSS 111 safety rule: touch NEVER dismisses Reverse while hardware reverse is engaged.

mod drag;
mod finish;
mod screens;

use super::data::{HOME_STOP_CARPLAY, VehicleSettingsGroup};
use super::{
    AudioSource, ConfirmKind, KodoEngine, LifecycleOpState, MaintenanceEditRowKind,
    MaintenanceServiceId, Screen, TouchEventKind, VehicleTab, VehicleZone, VolHudPhase,
};
use crate::layout::{
    HIT_AUDIO_WAVE, HIT_HOME_CARPLAY_STATUS, HIT_MAPS_CARPLAY_STATUS, HIT_MID_CALL_TIMER,
    HIT_SUB_CARPLAY_STATUS, HIT_VOL_CRESCENT, VEHICLE_MAINT_SLIDER_HIT_X0,
    VEHICLE_MAINT_SLIDER_HIT_X1, confirm_list_shift_y, confirm_touch_action_idx_shifted,
    slider_expanded_hit_rect, vehicle_maint_edit_row_at, vehicle_maint_slider_x_to_norm,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragMode {
    Tap,
    Vol,
    HomeSwipe,
    DeviceSwipe,
    DeviceDive,
    SetScroll,
    SetSlider,
    VehMaintSlider,
    MaintCarOrbit,
    WarnListScroll,
    FmWave,
    MapPan,
}

/// Vertical drag distance (`160 px`) for 1:1 full `0.0 -> 1.0` Home <-> Device Horizon dive.
pub(super) const FULL_DIVE_PX: f32 = 160.0;
/// Zero-alloc sliding-window sample ring capacity (`8` samples = `~80 ms` at 100 Hz LVDS).
const TOUCH_SAMPLE_CAP: usize = 8;
/// Sliding-window span (`80 ms`) for release velocity estimation across all touch gestures.
const TOUCH_VEL_WINDOW_S: f64 = 0.080;
/// Minimum preferred window span (`25 ms`) to suppress single-sample capacitive quantization noise.
const TOUCH_VEL_MIN_DT_S: f64 = 0.025;
/// Rejects a final `< 8 ms` lift-jitter micro-sample on finger up when sufficient history exists.
const TOUCH_VEL_LIFT_JITTER_S: f64 = 0.008;
/// Pre-lift idle pause threshold (`65 ms`): pausing finger before lift zeroes release inertia.
const TOUCH_VEL_IDLE_CUTOFF_MS: f64 = 65.0;
/// Maximum Settings inertial coast velocity (`1,200 px/s`; `1200 / 6.5 = ~185 px` coast).
pub(super) const MAX_SET_FLING_VY: f32 = 1_200.0;
/// Settings exponential coast stop floor (`12 px/s`).
pub(super) const SET_SCROLL_STOP_VY: f32 = 12.0;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TouchSample {
    pub t: f64,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ConfirmTouchPress {
    pub kind: ConfirmKind,
    pub down_idx: Option<u8>,
    pub prev_focus_idx: u8,
    pub down_shift_y: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TouchDrag {
    pub x0: f32,
    pub y0: f32,
    pub x: f32,
    pub y: f32,
    pub last_x: f32,
    pub last_y: f32,
    pub last_t: f64,
    pub samples: [TouchSample; TOUCH_SAMPLE_CAP],
    pub sample_len: usize,
    pub sample_head: usize,
    pub vx: f32,
    pub vy: f32,
    pub moved: bool,
    pub mode: DragMode,
    pub home_start_scroll: f32,
    pub dive_start: f32,
    pub scroll_start_y: f32,
    pub slider_group: Option<VehicleSettingsGroup>,
    pub slider_cat_idx: usize,
    pub slider_row_idx: usize,
    pub started_on_lifecycle_failed: bool,
    pub confirm_press: Option<ConfirmTouchPress>,
}

impl TouchDrag {
    pub(super) fn push_sample(&mut self, t: f64, x: f32, y: f32) {
        self.samples[self.sample_head] = TouchSample { t, x, y };
        self.sample_head = (self.sample_head + 1) % TOUCH_SAMPLE_CAP;
        self.sample_len = (self.sample_len + 1).min(TOUCH_SAMPLE_CAP);
    }

    fn sample_from_newest(&self, back: usize) -> Option<TouchSample> {
        if back >= self.sample_len {
            return None;
        }
        let idx = (self.sample_head + TOUCH_SAMPLE_CAP - 1 - back) % TOUCH_SAMPLE_CAP;
        Some(self.samples[idx])
    }

    /// Estimate velocity (`px/s`) across a 60–80 ms sliding window (`[TouchSample; 8]`).
    /// On release (`for_release == true`), applies a 65 ms pre-lift idle cutoff and skips a
    /// final `< 8 ms` lift-jitter micro-sample whenever `>= 15 ms` of prior motion exists.
    pub(super) fn window_velocity(&self, now_s: f64, for_release: bool) -> (f32, f32) {
        if self.sample_len < 2 {
            return (0.0, 0.0);
        }
        let Some(newest) = self.sample_from_newest(0) else {
            return (0.0, 0.0);
        };
        if for_release && (now_s - newest.t) * 1000.0 > TOUCH_VEL_IDLE_CUTOFF_MS {
            return (0.0, 0.0);
        }

        let mut end_back = 0usize;
        if for_release
            && self.sample_len >= 3
            && let (Some(prev), Some(oldest_all)) = (
                self.sample_from_newest(1),
                self.sample_from_newest(self.sample_len - 1),
            )
            && (newest.t - prev.t) < TOUCH_VEL_LIFT_JITTER_S
            && (prev.t - oldest_all.t) >= 0.015
        {
            end_back = 1;
        }
        let Some(end) = self.sample_from_newest(end_back) else {
            return (0.0, 0.0);
        };

        let mut best_25ms: Option<TouchSample> = None;
        let mut best_any: Option<TouchSample> = None;
        for back in (end_back + 1)..self.sample_len {
            let Some(cand) = self.sample_from_newest(back) else {
                break;
            };
            let dt = end.t - cand.t;
            if dt > TOUCH_VEL_WINDOW_S {
                break;
            }
            if dt >= 0.004 {
                best_any = Some(cand);
                if dt >= TOUCH_VEL_MIN_DT_S {
                    best_25ms = Some(cand);
                }
            }
        }
        let Some(start) = best_25ms.or(best_any) else {
            if let Some(prev) = self.sample_from_newest(end_back + 1) {
                let dt = (end.t - prev.t) as f32;
                if dt >= 0.004 {
                    return ((end.x - prev.x) / dt, (end.y - prev.y) / dt);
                }
            }
            return (0.0, 0.0);
        };
        let dt = (end.t - start.t) as f32;
        ((end.x - start.x) / dt, (end.y - start.y) / dt)
    }
}

impl KodoEngine {
    pub(crate) fn handle_touch(&mut self, kind: TouchEventKind, x: f32, y: f32, now_s: f64) {
        if self.boot_veil.should_swallow_touch() {
            match kind {
                TouchEventKind::Move => return,
                TouchEventKind::Up | TouchEventKind::Cancel => {
                    self.boot_veil.clear_swallow_touch();
                    return;
                }
                TouchEventKind::Down => {
                    self.boot_veil.clear_swallow_touch();
                }
            }
        }
        match kind {
            TouchEventKind::Down => self.touch_down(x, y, now_s),
            TouchEventKind::Move => self.touch_move(x, y, now_s),
            TouchEventKind::Up => self.touch_finish(x, y, now_s, false),
            TouchEventKind::Cancel => self.touch_finish(x, y, now_s, true),
        }
    }

    fn is_carplay_return_touch_target(&self, x: f32, y: f32) -> bool {
        if !self.carplay_live || self.modals.is_open() || self.is_lifecycle_op_blocking_input() {
            return false;
        }
        match self.screen {
            Screen::Home if !self.horizon.is_device_horizon_open() => {
                HIT_HOME_CARPLAY_STATUS.contains_half_open(x, y)
            }
            Screen::Settings | Screen::Fm => {
                HIT_SUB_CARPLAY_STATUS.contains_x_incl_y_excl(x, y)
                    || (self.frame.volume.active_call_secs.is_some()
                        && HIT_MID_CALL_TIMER.contains(x, y))
            }
            Screen::Maps => {
                HIT_MAPS_CARPLAY_STATUS.contains_x_incl_y_excl(x, y)
                    || (self.frame.volume.active_call_secs.is_some()
                        && HIT_MID_CALL_TIMER.contains(x, y))
            }
            Screen::Vehicle => HIT_SUB_CARPLAY_STATUS.contains_x_incl_y_excl(x, y),
            Screen::Home | Screen::CarPlay | Screen::CarPlayStandby | Screen::Reverse => false,
        }
    }

    fn touch_down(&mut self, x: f32, y: f32, now_s: f64) {
        if !self.sleep.is_awake() {
            self.set_awake(true);
            return;
        }
        // Any touch on a non-CarPlay native screen cancels a pending CarPlay auto-foreground
        // EXCEPT when landing directly on a CarPlay return pill / mid-call pill.
        if self.cp_launch.pending_foreground
            && !self.is_carplay_return_touch_target(x, y)
            && (self.screen != Screen::Home
                || self.home_idx != HOME_STOP_CARPLAY
                || self.horizon.is_device_horizon_open())
        {
            self.cp_launch.pending_foreground = false;
        }

        // Mid-glide iOS touch catch: touching while gliding catches right at current visual offset.
        if self.screen == Screen::Home {
            self.springs.home_scroll.vel = 0.0;
            self.springs.dev_pos_s.vel = 0.0;
            self.springs.dive_s.vel = 0.0;
        }
        if self.screen == Screen::Settings && y >= self.settings_list_layout().pane_top_y {
            self.springs.set_scroll_y.vel = 0.0;
            self.set_scroll_inertia_vy = 0.0;
        }
        if self.screen == Screen::Maps {
            self.map.pan_vx_px = 0.0;
            self.map.pan_vy_px = 0.0;
        }

        let mut drag = TouchDrag {
            x0: x,
            y0: y,
            x,
            y,
            last_x: x,
            last_y: y,
            last_t: now_s,
            samples: [TouchSample::default(); TOUCH_SAMPLE_CAP],
            sample_len: 0,
            sample_head: 0,
            vx: 0.0,
            vy: 0.0,
            moved: false,
            mode: DragMode::Tap,
            home_start_scroll: if self.horizon.is_device_horizon_open() {
                self.springs.dev_pos_s.v
            } else {
                self.springs.home_scroll.v
            },
            dive_start: self.springs.dive_s.v,
            scroll_start_y: self.springs.set_scroll_y.v,
            slider_group: None,
            slider_cat_idx: 0,
            slider_row_idx: 0,
            started_on_lifecycle_failed: self.screen != Screen::Reverse
                && matches!(self.lifecycle.op_state, LifecycleOpState::Failed { .. }),
            confirm_press: None,
        };
        drag.push_sample(now_s, x, y);

        // Priority 1: Direct vertical drag along active Macro Right Crescent (x >= 680, y = 34..=446)
        // (allowed during Reverse even when a non-Reverse confirmation overlay is hidden behind Reverse).
        if self.vol.phase != VolHudPhase::Hidden
            && self.effective_vol_alpha() > 0.35
            && HIT_VOL_CRESCENT.contains(x, y)
            && (self.screen == Screen::Reverse
                || (!self.modals.is_open() && !self.is_lifecycle_op_blocking_input()))
        {
            drag.mode = DragMode::Vol;
            drag.moved = true;
            self.drag = Some(drag);
            self.apply_vol_touch_y(y);
            return;
        }

        // Priority 1b: Any touch outside an active Volume crescent while on Boot Veil
        // immediately disarms boot auto-launch and dissolves Veil (`140 ms`) straight to Home.
        if self.boot_veil.is_active()
            && self.screen == Screen::Home
            && !self.modals.is_open()
            && !self.is_lifecycle_op_blocking_input()
        {
            self.dismiss_boot_veil_to_home(true, true);
            return;
        }

        // Step-3 pure-obsidian lifecycle overlay blocks background touch (only [Done] on Failed)
        if self.screen != Screen::Reverse && self.is_lifecycle_op_blocking_input() {
            self.drag = Some(drag);
            return;
        }

        // If Confirmation Overlay is active (and not in Reverse), capture cleanly and apply
        // immediate tactile touch-down selection feedback on the tapped action row.
        if self.screen != Screen::Reverse
            && let Some(kind) = self.modals.active()
        {
            let prev_focus_idx = self.modals.focus_idx();
            let down_shift_y = confirm_list_shift_y(self.springs.confirm_focus_y.v);
            let down_idx =
                confirm_touch_action_idx_shifted(kind.action_count(), x, y, down_shift_y);
            if let Some(idx) = down_idx {
                self.set_confirm_focus_idx(idx);
            }
            drag.confirm_press = Some(ConfirmTouchPress {
                kind,
                down_idx,
                prev_focus_idx,
                down_shift_y,
            });
            self.drag = Some(drag);
            return;
        }

        // Priority 2: Direct horizontal drag on active inline Settings slider
        if self.screen == Screen::Settings && self.has_active_slider_row() {
            let layout = self.settings_list_layout();
            let y_row = layout.row_top + (self.set_row_idx as f32) * layout.row_pitch
                - self.springs.set_scroll_y.v;
            if slider_expanded_hit_rect(y_row).contains(x, y) {
                let target = self.active_settings_target();
                drag.mode = DragMode::SetSlider;
                drag.slider_group = self.active_settings_group();
                drag.slider_cat_idx = self.set_cat_idx;
                drag.slider_row_idx = self.set_row_idx;
                self.drag = Some(drag);
                self.apply_slider_touch_x(target, self.set_row_idx, x);
                return;
            }
        }

        // Priority 2b: Direct horizontal drag on Concept C Maintenance Distance/Time slider
        if self.screen == Screen::Vehicle
            && self.vehicle_app.tab == VehicleTab::Maintenance
            && self.vehicle_app.maint_editing
            && (VEHICLE_MAINT_SLIDER_HIT_X0..=VEHICLE_MAINT_SLIDER_HIT_X1).contains(&x)
        {
            let svc = MaintenanceServiceId::from_index(self.vehicle_app.maint_focus_row);
            let (rows, row_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
            if let Some(er) = vehicle_maint_edit_row_at(x, y, row_count)
                && matches!(
                    rows[er],
                    MaintenanceEditRowKind::DistanceSlider | MaintenanceEditRowKind::TimeSlider
                )
            {
                self.vehicle_app.zone = VehicleZone::Actions;
                self.vehicle_app.maint_edit_row = er;
                self.vehicle_app.maint_adjusting = true;
                drag.mode = DragMode::VehMaintSlider;
                drag.slider_cat_idx = svc.index();
                drag.slider_row_idx = er;
                self.drag = Some(drag);
                self.set_maint_slider_norm(svc, rows[er], vehicle_maint_slider_x_to_norm(x));
                return;
            }
        }

        // Priority 3: Direct touch scrub/tune along FM/USB woven silk wave
        if self.screen == Screen::Fm && HIT_AUDIO_WAVE.contains(x, y) && self.can_drag_fm_wave() {
            drag.mode = DragMode::FmWave;
        }

        // Mid-spin Maintenance 3D turntable catch: grabbing a spinning car freezes it cleanly
        // under the finger without jumping and consumes a zero-motion tap so it never triggers a
        // service-zone tap underneath.
        if self.can_maint_car_orbit()
            && Self::in_maint_3d_stage(x, y)
            && self.vehicle_3d.stop_maint_orbit_fling()
        {
            drag.mode = DragMode::MaintCarOrbit;
        }

        self.drag = Some(drag);
    }

    fn can_drag_fm_wave(&self) -> bool {
        match self.audio.source {
            AudioSource::Fm => self.audio.fm_tuner_available,
            AudioSource::Usb => !self.usb_tracks.is_empty(),
        }
    }
}
