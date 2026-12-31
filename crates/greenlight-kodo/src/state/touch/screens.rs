//! Per-screen tap parity handlers for CarPlay Standby, Maps, Vehicle, Home, Settings, and Audio.

use super::super::data::{
    FM_PRESETS, HOME_ITEMS, HOME_STOP_CARPLAY, SettingRowId, preset_center_x,
    settings_cat_index_at_x,
};
use super::super::nav::NavRoute;
use super::super::settings::settings_row_screen_y_with_layout;
use super::super::{
    AudioSource, EconomyDisplayMode, FmMode, KodoAction, KodoEngine, MaintenanceServiceId,
    STANDBY_ROW_PITCH, STANDBY_ROW_TOP, Screen, SettingKind, SettingsRowAction, SettingsZone,
    StandbyMode, VehicleTab, VehicleZone, ease_out_cubic_01,
};
use super::TouchDrag;
use crate::layout::{
    AUDIO_BOTTOM_SHELF_TOP_Y, DEV_HORIZON_LEFT_MAX_X, DEV_HORIZON_RIGHT_MIN_X, HIT_AUDIO_WAVE,
    HIT_DEV_HORIZON_CENTER, HIT_DEV_QR_ACTION, HIT_FM_TAB, HIT_HOME_BEADS, HIT_HOME_CARPLAY_STATUS,
    HIT_HOME_DOWN_BUMP, HIT_HORIZON_BREADCRUMB, HIT_MAPS_CARPLAY_STATUS, HIT_MAPS_COMPASS,
    HIT_MAPS_RECENTER, HIT_MAPS_ZOOM_MINUS, HIT_MAPS_ZOOM_PLUS, HIT_MID_CALL_TIMER,
    HIT_PAIRING_HORIZON_CTA, HIT_SETTINGS_RAIL, HIT_STANDBY_DEVICE_LIST, HIT_STANDBY_FAULT_CTA,
    HIT_STANDBY_PAIRING_CTA, HIT_SUB_CARPLAY_STATUS, HIT_TOP_BACK_GROUP_TITLE, HIT_USB_TAB,
    HIT_VEHICLE_ECO_CHART_TOGGLE, HIT_VEHICLE_ECO_RESET, HIT_VEHICLE_SUBPAGE_BACK,
    HIT_VEHICLE_TABS, HIT_WARNING_DETAIL_NEXT, HIT_WARNING_DETAIL_PREV, HOME_TAP_LEFT_MAX_X,
    HOME_TAP_RIGHT_MIN_X, PHONE_INLINE_DISMISS_BELOW_DY, SETTINGS_ROW_HALF_HIT_H,
    SLIDER_REST_HIT_X0, SLIDER_REST_HIT_X1, VEHICLE_MAINT_WARNINGS_ROW, device_dot_index_at,
    home_bead_index_at_x, phone_inline_action_band, slider_expanded_hit_rect,
    slider_rest_x_to_norm, usb_track_index_at_x, vehicle_maint_action_at,
    vehicle_maint_chassis_service_at, vehicle_maint_edit_row_at, vehicle_tab_index_at_x_for,
    vehicle_warnings_list_metrics, vehicle_warnings_list_row_at,
};
use crate::tokens::SCREEN_CENTER_X;

impl KodoEngine {
    pub(super) fn tap_carplay_standby(&mut self, x: f32, y: f32) {
        match self.bt.standby_mode {
            StandbyMode::Pairing => {
                // Bottom open-space action ("Cancel" / "Pair Again")
                if HIT_STANDBY_PAIRING_CTA.contains(x, y) {
                    self.cmd_push();
                }
            }
            StandbyMode::DeviceList => {
                if HIT_STANDBY_DEVICE_LIST.contains(x, y) {
                    let row_count = self.paired_devices.len() + 1;
                    let scroll_top = self.bt.standby_row_idx.saturating_sub(3);
                    let vis_i = ((y - STANDBY_ROW_TOP) / STANDBY_ROW_PITCH).round() as isize;
                    if (0..4).contains(&vis_i) {
                        let idx = scroll_top + (vis_i as usize);
                        if idx < row_count {
                            self.bt.standby_row_idx = idx;
                            if idx < self.paired_devices.len() {
                                if self.is_device_carplay_connecting(idx) {
                                    self.cancel_connecting_device();
                                } else if self.is_device_carplay_connected(idx) {
                                    self.go_screen(Screen::CarPlay);
                                } else {
                                    self.initiate_connect_device(idx, true);
                                }
                            } else {
                                self.start_pairing_horizon(Screen::Home, false);
                            }
                        }
                    }
                }
            }
            StandbyMode::Fault => {
                // Centered "Retry CarPlay" action (y=382, touch target y>=330)
                if HIT_STANDBY_FAULT_CTA.contains(x, y) {
                    self.cmd_push();
                }
            }
        }
    }

    pub(super) fn tap_maps(&mut self, x: f32, y: f32) {
        // Mid-call top-center timer tap target (140x64 centered at 400,34) jumps straight to CarPlay
        if self.frame.volume.active_call_secs.is_some()
            && self.carplay_live
            && HIT_MID_CALL_TIMER.contains(x, y)
        {
            self.go_screen(Screen::CarPlay);
            return;
        }
        // Top-right CarPlay quick-return dot / Wi-Fi
        if HIT_MAPS_CARPLAY_STATUS.contains_x_incl_y_excl(x, y) && self.carplay_live {
            self.go_screen(Screen::CarPlay);
            return;
        }
        if !self.map.pack_loaded {
            return;
        }
        // Quiet right-margin single-finger touch zoom ("+" at 758,212; "-" at 758,268; 56x56 hit)
        if HIT_MAPS_ZOOM_PLUS.contains(x, y) {
            self.nudge_map_zoom(1.0);
            return;
        }
        if HIT_MAPS_ZOOM_MINUS.contains(x, y) {
            self.nudge_map_zoom(-1.0);
            return;
        }
        // Bottom-right Compass (758,446; 72x68 hit) toggles Heading-Up <-> North-Up
        if HIT_MAPS_COMPASS.contains(x, y) {
            self.toggle_map_orientation();
            return;
        }
        // Bottom-center "Recenter" (400,446; 180x64 hit) when panned off vehicle
        if self.map.panned && HIT_MAPS_RECENTER.contains(x, y) {
            self.recenter_map();
        }
    }

    pub(super) fn tap_vehicle(&mut self, d: TouchDrag, x: f32, y: f32) {
        // Top-right live CarPlay dot + Wi-Fi jumps straight back into CarPlay
        if HIT_SUB_CARPLAY_STATUS.contains_x_incl_y_excl(x, y) && self.carplay_live {
            self.go_screen(Screen::CarPlay);
            return;
        }
        match self.nav_stack.top() {
            NavRoute::VehicleWarningsList => {
                if HIT_VEHICLE_SUBPAGE_BACK.contains_half_open(d.x0, d.y0)
                    && HIT_VEHICLE_SUBPAGE_BACK.contains_half_open(x, y)
                {
                    self.navigate_back();
                    return;
                }
                let snap = self.warnings.snapshot();
                let total = snap.count();
                if total > 0 {
                    let (_, _, vis_rows) = vehicle_warnings_list_metrics(total);
                    let vis_count = total.saturating_sub(snap.list_scroll_top).min(vis_rows);
                    if let Some(vis_i) = vehicle_warnings_list_row_at(x, y, vis_count, total)
                        && vehicle_warnings_list_row_at(d.x0, d.y0, vis_count, total) == Some(vis_i)
                    {
                        let abs_i = snap.list_scroll_top + vis_i;
                        if let Some(&id) = snap.as_slice().get(abs_i) {
                            self.open_vehicle_warning_detail(id);
                        }
                    }
                }
                return;
            }
            NavRoute::VehicleWarningDetail(_) => {
                if HIT_VEHICLE_SUBPAGE_BACK.contains_half_open(d.x0, d.y0)
                    && HIT_VEHICLE_SUBPAGE_BACK.contains_half_open(x, y)
                {
                    self.navigate_back();
                    return;
                }
                if HIT_WARNING_DETAIL_PREV.contains_half_open(d.x0, d.y0)
                    && HIT_WARNING_DETAIL_PREV.contains_half_open(x, y)
                {
                    self.step_warning_detail(-1);
                    return;
                }
                if HIT_WARNING_DETAIL_NEXT.contains_half_open(d.x0, d.y0)
                    && HIT_WARNING_DETAIL_NEXT.contains_half_open(x, y)
                {
                    self.step_warning_detail(1);
                    return;
                }
                return;
            }
            _ => {}
        }
        // Single-row top-bar Vehicle tabs (equipment-honest 3-tab or 2-tab layout)
        if HIT_VEHICLE_TABS.contains(x, y) {
            if let Some(tab_idx) = vehicle_tab_index_at_x_for(x, self.vehicle_has_ieloop()) {
                self.select_vehicle_tab(VehicleTab::from_index(tab_idx));
            }
            return;
        }
        match self.vehicle_app.tab {
            VehicleTab::IEloop => {}
            VehicleTab::Economy => match self.economy_display_mode() {
                EconomyDisplayMode::SereneEmpty => {}
                EconomyDisplayMode::SavedOnly => {
                    if HIT_VEHICLE_ECO_RESET.contains(x, y) {
                        self.vehicle_app.zone = VehicleZone::Actions;
                        self.vehicle_app.action_idx = 1;
                        self.request_vehicle_avg_fuel_reset();
                    }
                }
                EconomyDisplayMode::Live => {
                    if HIT_VEHICLE_ECO_CHART_TOGGLE.contains(x, y) {
                        self.vehicle_app.zone = VehicleZone::Actions;
                        self.vehicle_app.action_idx = 0;
                        self.toggle_vehicle_eco_chart_view();
                    } else if HIT_VEHICLE_ECO_RESET.contains(x, y) {
                        self.vehicle_app.zone = VehicleZone::Actions;
                        self.vehicle_app.action_idx = 1;
                        self.request_vehicle_avg_fuel_reset();
                    }
                }
            },
            VehicleTab::Maintenance => {
                // Left-half top-down Mazda3 chassis tap selects matching service
                if let Some(svc_idx) = vehicle_maint_chassis_service_at(x, y) {
                    self.vehicle_app.zone = VehicleZone::Actions;
                    self.vehicle_app.maint_focus_row = svc_idx;
                    self.vehicle_app.action_idx = svc_idx;
                    self.vehicle_app.maint_edit_row = 0;
                    self.vehicle_app.maint_adjusting = false;
                    if self.vehicle_app.maint_editing {
                        self.nav_stack.replace_top(NavRoute::VehicleMaintDetail(
                            MaintenanceServiceId::from_index(svc_idx),
                        ));
                    }
                    return;
                }
                if d.x0 < crate::layout::VEHICLE_MAINT_DIVIDER_X {
                    return;
                }
                if self.vehicle_app.maint_editing {
                    let svc = MaintenanceServiceId::from_index(self.vehicle_app.maint_focus_row);
                    let (_, row_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
                    if let Some(er) = vehicle_maint_edit_row_at(x, y, row_count) {
                        self.vehicle_app.zone = VehicleZone::Actions;
                        self.activate_maint_edit_row(svc, er);
                    }
                } else if let Some(idx) = vehicle_maint_action_at(x, y) {
                    if idx == VEHICLE_MAINT_WARNINGS_ROW {
                        self.open_vehicle_warnings_list();
                    } else {
                        self.open_vehicle_maint_detail(MaintenanceServiceId::from_index(idx));
                    }
                }
            }
        }
    }

    pub(super) fn tap_home(&mut self, x: f32, y: f32) {
        // In-Place Bloomed Pairing Horizon touch parity
        if self.horizon.is_pairing_open() {
            if HIT_HORIZON_BREADCRUMB.contains_x_incl_y_excl(x, y) {
                self.exit_pairing_horizon();
            } else if HIT_PAIRING_HORIZON_CTA.contains(x, y) {
                self.cmd_push();
            }
            return;
        }
        // Spatial Device Horizon touch parity (NO top-left `<`; top-center "CarPlay" lifts back!)
        if self.horizon.is_device_horizon_open() {
            if HIT_HORIZON_BREADCRUMB.contains_x_incl_y_excl(x, y) {
                self.close_device_horizon(false);
                return;
            }
            let stops_len = self.paired_devices.len() + 1;
            if let Some(idx) = device_dot_index_at(x, y, stops_len) {
                self.dev_idx = idx;
                return;
            }
            if x < DEV_HORIZON_LEFT_MAX_X {
                self.cmd_rotate(-1);
            } else if x > DEV_HORIZON_RIGHT_MIN_X {
                self.cmd_rotate(1);
            } else if HIT_DEV_HORIZON_CENTER.contains(x, y) {
                self.cmd_push();
            }
            return;
        }
        // Top-left live CarPlay dot + Wi-Fi jumps straight back into CarPlay
        if HIT_HOME_CARPLAY_STATUS.contains_half_open(x, y) && self.carplay_live {
            self.go_screen(Screen::CarPlay);
            return;
        }
        // Stop 0 below-horizon phone/⌄ cue triggers exact same Down-Bump into Spatial Device Horizon!
        if self.home_idx == HOME_STOP_CARPLAY
            && self.can_down_bump_devices()
            && HIT_HOME_DOWN_BUMP.contains(x, y)
        {
            self.open_device_horizon();
            return;
        }
        // Bottom 4-bead liquid-mercury indicator jumps straight to stop 0..3
        if HIT_HOME_BEADS.contains(x, y) {
            let b = home_bead_index_at_x(x, HOME_ITEMS.len());
            self.home_idx = b;
            if b != 0 {
                self.disarm_boot_auto_launch();
                self.cp_launch.pending_foreground = false;
            }
            return;
        }
        if x < HOME_TAP_LEFT_MAX_X {
            self.cmd_rotate(-1);
        } else if x > HOME_TAP_RIGHT_MIN_X {
            self.cmd_rotate(1);
        } else {
            self.cmd_push();
        }
    }

    pub(super) fn tap_settings(&mut self, d: TouchDrag, x: f32, y: f32) {
        // Inside any Settings sub-page, tapping the flush-left `< <Title>` header
        // routes straight into the single `navigate_back()` SSOT (clear of mid-call timer).
        if self.is_settings_subpage()
            && HIT_TOP_BACK_GROUP_TITLE.contains_half_open(d.x0, d.y0)
            && HIT_TOP_BACK_GROUP_TITLE.contains_half_open(x, y)
        {
            self.navigate_back();
            return;
        }
        // Mid-call top-center timer tap target (140x64 centered at 400,34) jumps straight to CarPlay
        if self.frame.volume.active_call_secs.is_some()
            && self.carplay_live
            && HIT_MID_CALL_TIMER.contains(x, y)
        {
            if self.set_zone == SettingsZone::Adjust {
                self.set_zone = SettingsZone::Pane;
            }
            self.go_screen(Screen::CarPlay);
            return;
        }
        // Top-right live CarPlay dot + Wi-Fi jumps straight back into CarPlay
        if HIT_SUB_CARPLAY_STATUS.contains_x_incl_y_excl(x, y) && self.carplay_live {
            if self.set_zone == SettingsZone::Adjust {
                self.set_zone = SettingsZone::Pane;
            }
            self.go_screen(Screen::CarPlay);
            return;
        }
        if self.nav_stack.top() == NavRoute::SettingsDevWifiQr {
            if HIT_DEV_QR_ACTION.contains(d.x0, d.y0) && HIT_DEV_QR_ACTION.contains(x, y) {
                self.close_dev_wifi_qr(None);
            }
            return;
        }
        let layout = self.settings_list_layout();
        // Settings -> Phones Inline Expanded Row touch parity (x < 400 left action, x >= 400 instant Forget, outside collapses)
        if let Some(exp_dev) = self.bt.expanded_phone_idx {
            let rows = self.active_settings_rows();
            if let Some(exp_row_i) = rows
                .iter()
                .position(|r| r.id == SettingRowId::CarPlayPairedDevice(exp_dev))
            {
                let exp_e = ease_out_cubic_01(self.springs.phone_expand_s.v.clamp(0.0, 1.0));
                let exp_y = settings_row_screen_y_with_layout(
                    rows,
                    exp_row_i,
                    Some(exp_dev),
                    exp_e,
                    self.springs.set_scroll_y.v,
                    layout,
                );
                if phone_inline_action_band(exp_y).contains(x, y) {
                    self.bt.phone_inline_action = if x < SCREEN_CENTER_X { 0 } else { 1 };
                    self.springs.phone_inline_action_s.target = self.bt.phone_inline_action as f32;
                    self.execute_expanded_phone_action();
                    return;
                }
                if y < exp_y - SETTINGS_ROW_HALF_HIT_H || y > exp_y + PHONE_INLINE_DISMISS_BELOW_DY
                {
                    self.collapse_expanded_phone(false);
                    return;
                }
            } else {
                self.collapse_expanded_phone(false);
            }
            return;
        }
        // If adjusting an inline slider, tapping outside its row commits cleanly
        if self.has_active_slider_row() {
            let y_row = layout.row_top + (self.set_row_idx as f32) * layout.row_pitch
                - self.springs.set_scroll_y.v;
            if slider_expanded_hit_rect(y_row).contains(x, y) {
                let target = self.active_settings_target();
                self.apply_slider_touch_x(target, self.set_row_idx, x);
            } else {
                self.set_zone = SettingsZone::Pane;
            }
            return;
        }
        if !self.is_settings_subpage() && HIT_SETTINGS_RAIL.contains_x_incl_y_excl(x, y) {
            if let Some(i) = settings_cat_index_at_x(x, self.settings.len()) {
                self.collapse_expanded_phone(true);
                self.settle_settings_sub_transition();
                self.set_cat_idx = i;
                self.set_row_idx = 0;
                self.set_scroll_idx = 0;
                self.set_zone = SettingsZone::Rail;
                self.nav_stack
                    .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
                self.sync_settings_scroll(true);
            }
        } else if d.y0 >= layout.pane_top_y
            && d.y0 <= layout.feather_bot_end
            && y >= layout.pane_top_y
            && y <= layout.feather_bot_end
        {
            let i = ((y + self.springs.set_scroll_y.v - layout.row_top) / layout.row_pitch).round()
                as isize;
            let row_len = self.active_settings_rows().len() as isize;
            let row_y =
                layout.row_top + (i as f32) * layout.row_pitch - self.springs.set_scroll_y.v;
            if i >= 0
                && i < row_len
                && row_y >= layout.feather_top0
                && row_y <= layout.feather_bot_end - 8.0
            {
                let target = self.active_settings_target();
                let row_i = i as usize;
                self.set_zone = SettingsZone::Pane;
                self.set_row_idx = row_i;
                self.sync_settings_scroll(false);

                let row = self.active_settings_rows()[row_i];
                match row.kind {
                    SettingKind::Toggle { on } => {
                        let new_on = !on;
                        self.set_row_toggle_in(target, row_i, new_on);
                    }
                    SettingKind::Cycle { options, idx } => {
                        // 1-tap touch cycle — zero modal trap!
                        let new_idx = (idx + 1) % options.len();
                        self.set_row_cycle_in(target, row_i, new_idx);
                    }
                    SettingKind::Slider { min, max, step, .. } => {
                        if let Some(badge) = self.setting_row_disabled_badge(row.id) {
                            self.set_status_notice_for(
                                Self::vehicle_setting_block_notice(row.id, badge),
                                3.0,
                            );
                        } else {
                            self.set_zone = SettingsZone::Adjust;
                            if (SLIDER_REST_HIT_X0..=SLIDER_REST_HIT_X1).contains(&x) {
                                let norm = slider_rest_x_to_norm(x);
                                let raw = (min as f32) + norm * ((max - min) as f32);
                                let snapped =
                                    ((raw / (step as f32)).round() as i32 * step).clamp(min, max);
                                self.set_row_slider_in(target, row_i, snapped);
                            }
                        }
                    }
                    SettingKind::Action { action, .. } => {
                        if let SettingsRowAction::ConnectPairedDevice(dev_idx) = action {
                            self.expand_settings_phone_row(dev_idx);
                        } else {
                            self.activate_settings_action(action);
                        }
                    }
                    SettingKind::Info { .. } => {
                        if row.id == SettingRowId::SystemOsVersion {
                            self.on_system_os_version_tap();
                        }
                    }
                }
            }
        }
    }

    pub(super) fn tap_fm(&mut self, x: f32, y: f32) {
        // Mid-call top-center timer tap target (140x64 centered at 400,34) jumps straight to CarPlay
        if self.frame.volume.active_call_secs.is_some()
            && self.carplay_live
            && HIT_MID_CALL_TIMER.contains(x, y)
        {
            self.go_screen(Screen::CarPlay);
            return;
        }
        // Top-right live CarPlay dot + Wi-Fi jumps straight back into CarPlay
        if HIT_SUB_CARPLAY_STATUS.contains_x_incl_y_excl(x, y) && self.carplay_live {
            self.go_screen(Screen::CarPlay);
            return;
        }
        if HIT_FM_TAB.contains_half_open(x, y) {
            self.set_audio_source(AudioSource::Fm);
            return;
        }
        if HIT_USB_TAB.contains_half_open(x, y) {
            self.set_audio_source(AudioSource::Usb);
            return;
        }

        if self.audio.source == AudioSource::Usb {
            if self.usb_tracks.is_empty() {
                return;
            }
            if y > AUDIO_BOTTOM_SHELF_TOP_Y {
                if let Some(i) = usb_track_index_at_x(x, self.usb_tracks.len()) {
                    self.audio.usb_idx = i;
                    self.push_action(KodoAction::UsbSelectTrack(self.audio.usb_idx));
                }
            } else if HIT_AUDIO_WAVE.contains(x, y) {
                self.apply_fm_touch_x(x);
            } else {
                self.audio.usb_playing = !self.audio.usb_playing;
                self.push_action(KodoAction::UsbSetPlaying(self.audio.usb_playing));
            }
            return;
        }
        if !self.audio.fm_tuner_available {
            return;
        }

        if y > AUDIO_BOTTOM_SHELF_TOP_Y {
            let mut best = 0usize;
            let mut best_d = f32::MAX;
            for i in 0..FM_PRESETS.len() {
                let d = (x - preset_center_x(i)).abs();
                if d < best_d {
                    best_d = d;
                    best = i;
                }
            }
            self.audio.fm_mode = FmMode::Presets;
            self.audio.preset_idx = best;
            self.set_tuned_freq(FM_PRESETS[best].freq);
        } else if HIT_AUDIO_WAVE.contains(x, y) {
            self.apply_fm_touch_x(x);
        }
    }
}
