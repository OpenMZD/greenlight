//! Live touch-move gesture classification, 1:1 drag tracking, and direct slider/wave/volume projection.

use super::super::data::{FM_PRESETS, HOME_ITEMS, HOME_STOP_CARPLAY};
use super::super::nav::NavRoute;
use super::super::settings::SettingsRowTarget;
use super::super::springs::rubber_band;
use super::super::{
    AudioSource, AudioStream, FmMode, HomeDragAxis, KodoAction, KodoEngine, MaintenanceServiceId,
    Screen, SettingKind, SettingsZone, VOL_TOUCH_Y_BOT, VOL_TOUCH_Y_TOP, VehicleTab,
    VolHudDisplaySnapshot, VolHudPhase, inverse_perceptual_volume_taper,
};
use super::{DragMode, FULL_DIVE_PX, TouchDrag};
use crate::layout::{
    FM_FREQ_MIN, FM_FREQ_SPAN, HIT_VEHICLE_MAINT_3D_STAGE, audio_wave_x_to_frac,
    confirm_action_tracked_hit_rect, confirm_list_shift_y, slider_expand_x_to_norm,
    vehicle_maint_slider_x_to_norm, vehicle_warnings_list_metrics,
};

impl KodoEngine {
    pub(super) fn touch_move(&mut self, x: f32, y: f32, now_s: f64) {
        let Some(mut drag) = self.drag else {
            return;
        };

        let step_dx = x - drag.last_x;
        let step_dy = y - drag.last_y;
        drag.push_sample(now_s, x, y);
        let (win_vx, win_vy) = drag.window_velocity(now_s, false);
        drag.vx = win_vx;
        drag.vy = win_vy;
        drag.last_x = x;
        drag.last_y = y;
        drag.last_t = now_s;

        let dx = x - drag.x0;
        let dy = y - drag.y0;
        drag.x = x;
        drag.y = y;

        // Never start background Home/Settings drags while Confirm or Step-3 overlay is open
        // (or while tracking a press that originated on a Confirm overlay).
        if self.screen != Screen::Reverse
            && (self.modals.is_open()
                || self.is_lifecycle_op_blocking_input()
                || drag.confirm_press.is_some())
        {
            if !self.is_lifecycle_op_blocking_input()
                && let Some(press) = drag.confirm_press
                && let Some(down_idx) = press.down_idx
                && self.modals.active() == Some(press.kind)
            {
                let live_shift_y = confirm_list_shift_y(self.springs.confirm_focus_y.v);
                let tracked = confirm_action_tracked_hit_rect(
                    press.kind.action_count(),
                    down_idx,
                    press.down_shift_y,
                    live_shift_y,
                );
                if tracked.contains(x, y) {
                    self.set_confirm_focus_idx(down_idx);
                } else {
                    self.set_confirm_focus_idx(press.prev_focus_idx);
                }
            }
            self.drag = Some(drag);
            return;
        }

        if self.update_locked_drag_mode(&mut drag, x, y, step_dx, step_dy, dx) {
            self.drag = Some(drag);
            return;
        }

        // Detect gesture intent once past 8px threshold
        if drag.mode == DragMode::Tap
            && (dx.abs() > 8.0 || dy.abs() > 8.0)
            && self.classify_tap_drag(&mut drag, x, dx, dy)
        {
            self.drag = Some(drag);
            return;
        }

        self.update_scroll_drag_mode(&drag, dx, dy);
        self.drag = Some(drag);
    }

    /// Handles already-committed direct-manipulation modes (`Vol`, `SetSlider`, `VehMaintSlider`,
    /// `FmWave`, `MapPan`). Returns `true` if handled and caller should return.
    fn update_locked_drag_mode(
        &mut self,
        drag: &mut TouchDrag,
        x: f32,
        y: f32,
        step_dx: f32,
        step_dy: f32,
        dx: f32,
    ) -> bool {
        match drag.mode {
            DragMode::Vol => {
                self.apply_vol_touch_y(y);
                true
            }
            DragMode::SetSlider => {
                if dx.abs() > 4.0 {
                    drag.moved = true;
                }
                let target = match drag.slider_group {
                    Some(g) => SettingsRowTarget::VehicleGroup(g),
                    None => SettingsRowTarget::Category(drag.slider_cat_idx),
                };
                self.apply_slider_touch_x(target, drag.slider_row_idx, x);
                true
            }
            DragMode::VehMaintSlider => {
                if dx.abs() > 4.0 {
                    drag.moved = true;
                }
                let svc = MaintenanceServiceId::from_index(drag.slider_cat_idx);
                let (rows, row_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
                if drag.slider_row_idx < row_count {
                    self.set_maint_slider_norm(
                        svc,
                        rows[drag.slider_row_idx],
                        vehicle_maint_slider_x_to_norm(x),
                    );
                }
                true
            }
            DragMode::FmWave => {
                if dx.abs() > 6.0 {
                    drag.moved = true;
                    self.apply_fm_touch_x(x);
                }
                true
            }
            DragMode::MapPan => {
                self.apply_map_pan_screen_delta(step_dx, step_dy);
                true
            }
            DragMode::MaintCarOrbit => {
                if dx.abs() > 4.0 || (y - drag.y0).abs() > 4.0 {
                    drag.moved = true;
                }
                self.apply_maint_car_orbit_delta(step_dx, step_dy);
                true
            }
            DragMode::Tap
            | DragMode::HomeSwipe
            | DragMode::DeviceSwipe
            | DragMode::DeviceDive
            | DragMode::SetScroll
            | DragMode::WarnListScroll => false,
        }
    }

    /// Classifies an uncommitted `DragMode::Tap` once pointer motion exceeds 8 px.
    /// Returns `true` if the gesture already applied its initial delta and should return immediately.
    fn classify_tap_drag(&mut self, drag: &mut TouchDrag, x: f32, dx: f32, dy: f32) -> bool {
        if self.screen == Screen::Maps && self.map.pack_loaded {
            drag.mode = DragMode::MapPan;
            drag.moved = true;
            self.map.dragging = true;
            self.apply_map_pan_screen_delta(dx, dy);
            return true;
        }
        if self.screen == Screen::Home
            && !self.horizon.is_pairing_open()
            && dy.abs() > dx.abs() * 1.15
            && ((!self.horizon.is_device_horizon_open()
                && self.home_idx == HOME_STOP_CARPLAY
                && self.can_down_bump_devices()
                && dy < 0.0
                && (160.0..=640.0).contains(&drag.x0)
                && (70.0..=405.0).contains(&drag.y0))
                || (self.horizon.is_device_horizon_open() && dy > 0.0 && drag.y0 >= 64.0))
        {
            drag.mode = DragMode::DeviceDive;
            drag.moved = true;
            self.home_drag = HomeDragAxis::VerticalDive;
            self.disarm_boot_auto_launch();
            self.cp_launch.pending_foreground = false;
            self.reconcile_pairing_dismiss_for_device_horizon();
            if !self.horizon.is_device_horizon_open() {
                let idx = self.primary_display_device_index().unwrap_or(0);
                self.dev_idx = idx;
                self.springs.dev_pos_s.snap(idx as f32);
            }
            return false;
        }
        if self.screen == Screen::Home && dx.abs() > dy.abs() {
            if self.horizon.is_pairing_open() {
                // Stay calm during Bluetooth pairing view
            } else if self.horizon.is_device_horizon_open() {
                drag.mode = DragMode::DeviceSwipe;
                drag.moved = true;
            } else {
                drag.mode = DragMode::HomeSwipe;
                drag.moved = true;
                self.home_drag = HomeDragAxis::Horizontal;
            }
            return false;
        }
        if self.screen == Screen::Settings
            && self.nav_stack.top() != NavRoute::SettingsDevWifiQr
            && drag.y0 >= self.settings_list_layout().pane_top_y
            && drag.y0 <= self.settings_list_layout().feather_bot_end
            && self.bt.expanded_phone_idx.is_none()
        {
            let layout = self.settings_list_layout();
            let hit_i = ((drag.y0 + self.springs.set_scroll_y.v - layout.row_top)
                / layout.row_pitch)
                .round() as isize;
            let hit_row_y =
                layout.row_top + (hit_i as f32) * layout.row_pitch - self.springs.set_scroll_y.v;
            let active_rows = self.active_settings_rows();
            let row_len = active_rows.len() as isize;
            let hit_is_slider = if hit_i >= 0
                && hit_i < row_len
                && hit_row_y >= layout.feather_top0
                && hit_row_y <= layout.feather_bot_end - 8.0
            {
                let hit_row = active_rows[hit_i as usize];
                matches!(hit_row.kind, SettingKind::Slider { .. })
                    && self.setting_row_disabled_badge(hit_row.id).is_none()
            } else {
                false
            };

            if hit_is_slider && dx.abs() > dy.abs() * 1.2 && drag.x0 >= 260.0 {
                let row_i = hit_i as usize;
                let target = self.active_settings_target();
                self.set_zone = SettingsZone::Adjust;
                self.set_row_idx = row_i;
                self.sync_settings_scroll(false);
                drag.mode = DragMode::SetSlider;
                drag.slider_group = self.active_settings_group();
                drag.slider_cat_idx = self.set_cat_idx;
                drag.slider_row_idx = row_i;
                drag.moved = true;
                self.apply_slider_touch_x(target, row_i, x);
                return true;
            }
            drag.mode = DragMode::SetScroll;
            drag.moved = true;
            return false;
        }
        if self.can_maint_car_orbit() && Self::in_maint_3d_stage(drag.x0, drag.y0) {
            drag.mode = DragMode::MaintCarOrbit;
            drag.moved = true;
            self.apply_maint_car_orbit_delta(dx, dy);
            return true;
        }
        if self.screen == Screen::Vehicle
            && self.nav_stack.top() == NavRoute::VehicleWarningsList
            && drag.y0 >= 66.0
            && dy.abs() > dx.abs() * 1.1
        {
            let total = self.warnings.snapshot().count();
            let (_, _, vis_rows) = vehicle_warnings_list_metrics(total);
            if total > vis_rows {
                drag.mode = DragMode::WarnListScroll;
                drag.scroll_start_y = self.warnings.list_scroll_top as f32;
                drag.moved = true;
            }
        }
        false
    }

    fn update_scroll_drag_mode(&mut self, drag: &TouchDrag, dx: f32, dy: f32) {
        match drag.mode {
            DragMode::DeviceDive => {
                let raw = drag.dive_start - dy / FULL_DIVE_PX;
                let s = if raw < 0.0 {
                    rubber_band(raw, 0.22).max(-0.08)
                } else if raw > 1.0 {
                    (1.0 + rubber_band(raw - 1.0, 0.22)).min(1.08)
                } else {
                    raw
                };
                self.springs.dive_s.v = s;
                self.springs.dive_s.target = s;
                self.springs.dive_s.vel = 0.0;
            }
            DragMode::DeviceSwipe => {
                let max_stop = self.paired_devices.len() as f32;
                let raw = drag.home_start_scroll - dx / 250.0;
                let s = if raw < 0.0 {
                    rubber_band(raw, 0.72)
                } else if raw > max_stop {
                    max_stop + rubber_band(raw - max_stop, 0.72)
                } else {
                    raw
                };
                self.springs.dev_pos_s.v = s;
                self.springs.dev_pos_s.target = s;
                self.springs.dev_pos_s.vel = ((-drag.vx / 250.0) * 0.35).clamp(-4.0, 4.0);
                let nearest = (s.round() as i32).clamp(0, max_stop as i32) as usize;
                self.dev_idx = nearest;
            }
            DragMode::HomeSwipe => {
                // 1:1 live finger-tracked Home Horizon with Apple iOS dampened rubber-band overscroll
                let max_stop = (HOME_ITEMS.len() - 1) as f32;
                let raw = drag.home_start_scroll - dx / 260.0;
                let s = if raw < 0.0 {
                    rubber_band(raw, 0.72)
                } else if raw > max_stop {
                    max_stop + rubber_band(raw - max_stop, 0.72)
                } else {
                    raw
                };
                self.springs.home_scroll.v = s;
                self.springs.home_scroll.target = s;
                self.springs.home_scroll.vel = ((-drag.vx / 260.0) * 0.35).clamp(-4.0, 4.0);
                let dot_clamped = s.clamp(-0.22, max_stop + 0.22);
                self.springs.dot_lead.v = dot_clamped;
                self.springs.dot_lead.target = dot_clamped;
                self.springs.dot_trail.target = dot_clamped;
                let nearest = (s.round() as i32).clamp(0, (HOME_ITEMS.len() - 1) as i32) as usize;
                if nearest != self.home_idx {
                    self.home_idx = nearest;
                    if nearest != 0 {
                        self.disarm_boot_auto_launch();
                        self.cp_launch.pending_foreground = false;
                    }
                }
                self.sync_home_drag_backdrops();
            }
            DragMode::SetScroll => {
                let layout = self.settings_list_layout();
                let row_len = self.active_settings_rows().len();
                let max_px =
                    (row_len.saturating_sub(layout.visible_rows) as f32) * layout.row_pitch;
                let mut next_y = drag.scroll_start_y - dy;
                if next_y < 0.0 {
                    next_y = rubber_band(next_y, 220.0);
                } else if next_y > max_px {
                    next_y = max_px + rubber_band(next_y - max_px, 220.0);
                }
                self.springs.set_scroll_y.v = next_y;
                self.springs.set_scroll_y.target = next_y;
                self.springs.set_scroll_y.vel = 0.0;
                self.set_scroll_inertia_vy = 0.0;
            }
            DragMode::WarnListScroll => {
                let total = self.warnings.snapshot().count();
                let (_, row_pitch, vis_rows) = vehicle_warnings_list_metrics(total);
                let max_top = total.saturating_sub(vis_rows) as i32;
                let delta_rows = (-dy / row_pitch).round() as i32;
                let next_top =
                    ((drag.scroll_start_y as i32) + delta_rows).clamp(0, max_top) as usize;
                self.warnings.list_scroll_top = next_top;
                if self.warnings.list_idx < next_top {
                    self.warnings.list_idx = next_top;
                } else if self.warnings.list_idx >= next_top + vis_rows {
                    self.warnings.list_idx = next_top + vis_rows - 1;
                }
            }
            DragMode::Tap
            | DragMode::Vol
            | DragMode::SetSlider
            | DragMode::VehMaintSlider
            | DragMode::MaintCarOrbit
            | DragMode::FmWave
            | DragMode::MapPan => {}
        }
    }

    #[inline]
    pub(super) fn can_maint_car_orbit(&self) -> bool {
        self.screen == Screen::Vehicle
            && self.vehicle_app.tab == VehicleTab::Maintenance
            && !matches!(
                self.nav_stack.top(),
                NavRoute::VehicleWarningsList | NavRoute::VehicleWarningDetail(_)
            )
            && !self.reverse.hw_engaged
            && !self.modals.is_open()
            && !self.is_lifecycle_op_blocking_input()
    }

    #[inline]
    pub(super) fn in_maint_3d_stage(x: f32, y: f32) -> bool {
        (HIT_VEHICLE_MAINT_3D_STAGE.x0..HIT_VEHICLE_MAINT_3D_STAGE.x1).contains(&x)
            && (HIT_VEHICLE_MAINT_3D_STAGE.y0..=HIT_VEHICLE_MAINT_3D_STAGE.y1).contains(&y)
    }

    fn apply_maint_car_orbit_delta(&mut self, dx_px: f32, dy_px: f32) {
        if !self.can_maint_car_orbit() {
            return;
        }
        let row_idx = self.vehicle_app.maint_focus_row.min(3) as u8;
        self.vehicle_3d.apply_maint_orbit_delta(
            dx_px,
            dy_px,
            row_idx,
            self.vehicle_app.maint_editing,
        );
    }

    pub(super) fn apply_maint_car_orbit_fling(&mut self, vx_px_s: f32, vy_px_s: f32) {
        if !self.can_maint_car_orbit() {
            self.vehicle_3d.stop_maint_orbit_fling();
            return;
        }
        let row_idx = self.vehicle_app.maint_focus_row.min(3) as u8;
        self.vehicle_3d.apply_maint_orbit_fling(
            vx_px_s,
            vy_px_s,
            row_idx,
            self.vehicle_app.maint_editing,
        );
    }

    pub(super) fn apply_fm_touch_x(&mut self, x: f32) {
        if self.audio.source == AudioSource::Usb {
            if let Some(trk) = self.usb_tracks.get_mut(self.audio.usb_idx) {
                let max_pos = (trk.dur_s - 1.0).max(0.0);
                trk.pos_s = (audio_wave_x_to_frac(x) * trk.dur_s).clamp(0.0, max_pos);
            }
        } else if self.audio.fm_tuner_available {
            let pct = audio_wave_x_to_frac(x).clamp(0.02, 0.98);
            let raw_freq = FM_FREQ_MIN + pct * FM_FREQ_SPAN;
            let odd_tenth = (((raw_freq - 0.1) * 5.0).round() / 5.0 + 0.1).clamp(87.9, 107.9);
            let new_freq = (odd_tenth * 10.0).round() / 10.0;
            self.audio.fm_mode = FmMode::FineTune;
            if let Some(m_idx) = FM_PRESETS
                .iter()
                .position(|p| (p.freq - new_freq).abs() < 0.06)
            {
                self.audio.preset_idx = m_idx;
            }
            self.set_tuned_freq(new_freq);
        }
    }

    pub(super) fn apply_slider_touch_x(
        &mut self,
        target: SettingsRowTarget,
        row_idx: usize,
        x: f32,
    ) {
        let row = match target {
            SettingsRowTarget::Category(cat_idx) => self
                .settings
                .get(cat_idx)
                .and_then(|cat| cat.rows.get(row_idx))
                .copied(),
            SettingsRowTarget::VehicleGroup(group) => {
                self.vehicle_group_rows[group.index()].get(row_idx).copied()
            }
            SettingsRowTarget::Wifi => self.wifi_rows.get(row_idx).copied(),
            SettingsRowTarget::Developer => self.dev_rows.get(row_idx).copied(),
        };
        let Some(row) = row else {
            return;
        };
        if let SettingKind::Slider { min, max, step, .. } = row.kind {
            let norm = slider_expand_x_to_norm(x);
            let raw = (min as f32) + norm * ((max - min) as f32);
            let snapped = ((raw / (step as f32)).round() as i32 * step).clamp(min, max);
            self.set_row_slider_in(target, row_idx, snapped);
        }
    }

    pub(super) fn apply_vol_touch_y(&mut self, y: f32) {
        // Pure UI touch-drag projection on the right crescent (0..=40): emits `KodoAction::SetVolume`
        // directly to Layer 1 (`mzdd`), which owns stream clamping/floors and echoes back `EvtVolumeUi`.
        let was_hidden = self.vol.phase == VolHudPhase::Hidden;
        let prev_hud_stream = self.current_vol_hud_stream();
        let s = self.vol.latched_stream.unwrap_or(self.vol.active_stream);
        let stream_changed = !was_hidden && prev_hud_stream != s;
        self.vol.hud_stream = Some(s);
        self.vol.latched_stream = Some(s);
        let vis_norm =
            ((VOL_TOUCH_Y_BOT - y) / (VOL_TOUCH_Y_BOT - VOL_TOUCH_Y_TOP)).clamp(0.0, 1.0);
        let norm = inverse_perceptual_volume_taper(vis_norm);
        let v = (norm * 40.0).round().clamp(0.0, 40.0) as u8;
        let prev_v = self.stream_volume(s);
        let prev_norm = self.current_vol_remembered_norm(s);
        let prev_muted = self.vol.music_muted;
        let prev_stream_muted =
            s == AudioStream::Music && (self.vol.music_muted || self.vol.music == 0);
        self.set_stream_volume(s, v);
        if s == AudioStream::Music && v > 0 && self.vol.music_muted {
            self.vol.music_muted = false;
        }
        if s == AudioStream::Music && (v > 0 || !self.vol.music_muted) {
            self.vol.remembered_music = v;
        }
        let target_norm = self.current_vol_remembered_norm(s);
        let now_muted = s == AudioStream::Music && (self.vol.music_muted || self.vol.music == 0);
        self.vol.hud_display = Some(VolHudDisplaySnapshot {
            level: if now_muted { 0 } else { v },
            remembered_norm: target_norm,
            muted: now_muted,
        });
        if was_hidden || stream_changed {
            self.springs.vol_norm.snap(prev_norm);
            self.springs
                .vol_mute_s
                .snap(if prev_stream_muted { 1.0 } else { 0.0 });
        }
        self.springs.vol_norm.target = target_norm;
        self.springs.vol_mute_s.target = if now_muted { 1.0 } else { 0.0 };
        let dir = if v > prev_v {
            1
        } else if v < prev_v {
            -1
        } else {
            0
        };
        self.wake_vol_hud(dir, now_muted);
        if v != prev_v || (s == AudioStream::Music && self.vol.music_muted != prev_muted) {
            self.push_action(KodoAction::SetVolume {
                stream: s,
                level: v,
                muted: s == AudioStream::Music && self.vol.music_muted,
            });
        }
    }
}
