//! Touch release inertia handoff and top-level modal / back-chevron / screen tap dispatch.

use super::super::data::HOME_ITEMS;
use super::super::{KodoEngine, Screen};
use super::{
    ConfirmTouchPress, DragMode, FULL_DIVE_PX, MAX_SET_FLING_VY, SET_SCROLL_STOP_VY, TouchDrag,
};
use crate::layout::{
    HIT_CARPLAY_OEM_RETURN, HIT_OVERLAY_ACTION_BAND, HIT_TOP_BACK, confirm_action_tracked_hit_rect,
    confirm_list_shift_y, top_back_hit_rect,
};

impl KodoEngine {
    pub(super) fn touch_finish(&mut self, x: f32, y: f32, now_s: f64, is_cancel: bool) {
        let Some(d) = self.drag.take() else {
            return;
        };
        self.home_drag.clear();
        self.map.dragging = false;

        if let Some(press) = d.confirm_press {
            self.finish_confirm_touch(d, press, x, y, is_cancel);
            return;
        }

        let (rel_vx, rel_vy) = if is_cancel {
            (0.0, 0.0)
        } else {
            d.window_velocity(now_s, true)
        };

        if self.finish_drag_gesture(d, rel_vx, rel_vy, is_cancel) {
            return;
        }

        let tap_dx = x - d.x0;
        let tap_dy = y - d.y0;
        if is_cancel || (tap_dx * tap_dx + tap_dy * tap_dy) > (22.0 * 22.0) {
            return;
        }

        self.dispatch_tap(d, x, y);
    }

    /// Commits inertial momentum for active drag modes. Returns `true` if release was consumed by
    /// a drag gesture (not a tap).
    fn finish_drag_gesture(
        &mut self,
        d: TouchDrag,
        rel_vx: f32,
        rel_vy: f32,
        is_cancel: bool,
    ) -> bool {
        match d.mode {
            DragMode::Vol | DragMode::SetSlider | DragMode::WarnListScroll => true,
            DragMode::MaintCarOrbit => {
                if is_cancel {
                    self.vehicle_3d.stop_maint_orbit_fling();
                } else if d.moved {
                    self.apply_maint_car_orbit_fling(rel_vx, rel_vy);
                }
                true
            }
            DragMode::MapPan => {
                // Smooth iOS inertial deceleration on 1-finger map drag release (#24)
                self.map.pan_vx_px = rel_vx.clamp(-2000.0, 2000.0);
                self.map.pan_vy_px = rel_vy.clamp(-2000.0, 2000.0);
                true
            }
            DragMode::DeviceDive => {
                let s = self.springs.dive_s.v;
                let was_open = self.horizon.is_device_horizon_open();
                let commit_open = if is_cancel {
                    was_open
                } else if !was_open {
                    s >= 0.35 || (rel_vy <= -380.0 && s >= 0.08)
                } else {
                    !(s <= 0.65 || (rel_vy >= 380.0 && s <= 0.92))
                };
                self.horizon.commit_device_dive(commit_open);
                self.springs.dive_s.target = if commit_open { 1.0 } else { 0.0 };
                self.springs.pairing_morph_s.target = 0.0;
                self.springs.dive_s.vel = (-rel_vy / FULL_DIVE_PX).clamp(-8.0, 8.0) * 0.85;
                true
            }
            DragMode::DeviceSwipe => {
                let max_stop = self.paired_devices.len() as i32;
                let vel_stops = (-rel_vx / 250.0).clamp(-10.0, 10.0);
                let projected = self.springs.dev_pos_s.v + vel_stops * 0.22;
                let target_idx = (projected.round() as i32).clamp(0, max_stop) as usize;
                self.dev_idx = target_idx;
                self.springs.dev_pos_s.target = target_idx as f32;
                self.springs.dev_pos_s.vel = vel_stops;
                true
            }
            DragMode::HomeSwipe => {
                // iOS inertial flick velocity projection + momentum handoff into spring
                let vel_stops = (-rel_vx / 260.0).clamp(-10.0, 10.0);
                let projected = self.springs.home_scroll.v + vel_stops * 0.22;
                let target_idx =
                    (projected.round() as i32).clamp(0, (HOME_ITEMS.len() - 1) as i32) as usize;
                self.home_idx = target_idx;
                if target_idx != 0 {
                    self.disarm_boot_auto_launch();
                }
                self.springs.home_scroll.target = target_idx as f32;
                self.springs.home_scroll.vel = vel_stops;
                self.springs.dot_lead.target = target_idx as f32;
                self.springs.dot_lead.vel = vel_stops * 1.15;
                self.springs.dot_trail.target = target_idx as f32;
                true
            }
            DragMode::SetScroll => {
                // True iOS exponential decay coast (`v0` capped at `1,200 px/s`, `exp(-6.5 * dt)`):
                // leaves `set_zone` and `set_row_idx` untouched and cushions overscroll via spring.
                let layout = self.settings_list_layout();
                let row_len = self.active_settings_rows().len();
                let max_top = row_len.saturating_sub(layout.visible_rows);
                let max_px = (max_top as f32) * layout.row_pitch;
                let cur_y = self.springs.set_scroll_y.v;
                let vel_y = (-rel_vy).clamp(-MAX_SET_FLING_VY, MAX_SET_FLING_VY);
                if cur_y < 0.0 || cur_y > max_px {
                    let edge_y = cur_y.clamp(0.0, max_px);
                    self.set_scroll_idx = if edge_y <= 0.0 { 0 } else { max_top };
                    self.springs.set_scroll_y.target = edge_y;
                    self.springs.set_scroll_y.vel = vel_y * 0.35;
                    self.set_scroll_inertia_vy = 0.0;
                } else if !is_cancel && vel_y.abs() >= SET_SCROLL_STOP_VY {
                    self.springs.set_scroll_y.target = cur_y;
                    self.springs.set_scroll_y.vel = 0.0;
                    self.set_scroll_inertia_vy = vel_y;
                } else {
                    self.set_scroll_idx = ((cur_y / layout.row_pitch).round() as isize)
                        .clamp(0, max_top as isize)
                        as usize;
                    self.springs.set_scroll_y.target = cur_y;
                    self.springs.set_scroll_y.vel = 0.0;
                    self.set_scroll_inertia_vy = 0.0;
                }
                true
            }
            DragMode::VehMaintSlider => {
                self.vehicle_app.maint_adjusting = false;
                true
            }
            DragMode::FmWave if d.moved => true,
            DragMode::FmWave | DragMode::Tap => false,
        }
    }

    fn dispatch_tap(&mut self, d: TouchDrag, x: f32, y: f32) {
        if self.screen == Screen::Reverse {
            // FMVSS 111 safety rule: never dismiss Reverse via touchscreen while hardware reverse is active!
            if !self.reverse.hw_engaged {
                let target = self.prev_screen;
                self.exit_reverse_to(target);
            }
            return;
        }

        // Step-3 pure-obsidian lifecycle overlay: only a fresh tap starting on Failed [Done]
        // (y0>=330, y>=330) dismisses — releasing a 2.0 s hold finger that just transitioned to
        // Failed NEVER accidentally dismisses the error before the driver reads it!
        if self.is_lifecycle_op_blocking_input() {
            if d.started_on_lifecycle_failed
                && HIT_OVERLAY_ACTION_BAND.contains(d.x0, d.y0)
                && HIT_OVERLAY_ACTION_BAND.contains(x, y)
            {
                self.try_dismiss_lifecycle_failure();
            }
            return;
        }

        // Defensive guard: a touch that did not originate on the active confirmation modal never
        // leaks into background screens.
        if self.modals.is_open() {
            return;
        }

        // Top-left `<` touch chevron routes into the unified hierarchical Back router with
        // single-tap root exit (`lift_tab_focus = false`) so touch drivers leave root Settings
        // or Vehicle in one tap while inner routes/modals/Adjust match physical Back 1:1.
        if let Some(back_rect) = top_back_hit_rect(self.screen)
            && back_rect.contains_half_open(d.x0, d.y0)
            && back_rect.contains_half_open(x, y)
        {
            self.touch_top_back();
            return;
        }

        match self.screen {
            Screen::Reverse => {}
            Screen::CarPlay => {
                if x < HIT_CARPLAY_OEM_RETURN.x1 && y > HIT_CARPLAY_OEM_RETURN.y0 {
                    self.disarm_boot_auto_launch();
                    self.go_screen(Screen::Home);
                }
            }
            Screen::CarPlayStandby => self.tap_carplay_standby(x, y),
            Screen::Maps => self.tap_maps(x, y),
            Screen::Vehicle => self.tap_vehicle(d, x, y),
            Screen::Home => self.tap_home(x, y),
            Screen::Settings => self.tap_settings(d, x, y),
            Screen::Fm => self.tap_fm(x, y),
        }
    }

    /// Finish a touch gesture that began on an open B3 Focus Confirmation overlay.
    ///
    /// Commits immediately on release inside the tracked shifted row (zero action latency), or
    /// restores the pre-touch focus index on slide-off / `TouchEventKind::Cancel`.
    fn finish_confirm_touch(
        &mut self,
        d: TouchDrag,
        press: ConfirmTouchPress,
        x: f32,
        y: f32,
        is_cancel: bool,
    ) {
        if self.screen == Screen::Reverse || self.is_lifecycle_op_blocking_input() {
            return;
        }
        let Some(active_kind) = self.modals.active() else {
            return;
        };
        if active_kind != press.kind {
            return;
        }
        if let Some(down_idx) = press.down_idx {
            let live_shift_y = confirm_list_shift_y(self.springs.confirm_focus_y.v);
            let tracked = confirm_action_tracked_hit_rect(
                active_kind.action_count(),
                down_idx,
                press.down_shift_y,
                live_shift_y,
            );
            if !is_cancel && tracked.contains(x, y) {
                self.set_confirm_focus_idx(down_idx);
                self.confirm_focused_overlay();
            } else {
                self.set_confirm_focus_idx(press.prev_focus_idx);
            }
            return;
        }
        let tap_dx = x - d.x0;
        let tap_dy = y - d.y0;
        if is_cancel || (tap_dx * tap_dx + tap_dy * tap_dy) > (22.0 * 22.0) {
            return;
        }
        let back_rect = top_back_hit_rect(self.screen).unwrap_or(HIT_TOP_BACK);
        if back_rect.contains_half_open(d.x0, d.y0) && back_rect.contains_half_open(x, y) {
            self.navigate_back();
        }
    }
}
