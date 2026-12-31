//! Commander rotary knob per-screen dispatch (`cmd_rotate`).

use super::super::nav::NavRoute;
use super::super::{
    AudioSource, EconomyDisplayMode, FM_PRESETS, FmMode, HOME_ITEMS, KodoAction, KodoEngine,
    MaintenanceServiceId, Screen, SettingKind, SettingsZone, StandbyMode, VehicleTab, VehicleZone,
};

impl KodoEngine {
    pub(crate) fn cmd_rotate(&mut self, delta: i32) {
        if !self.sleep.is_awake() {
            self.set_awake(true);
            return;
        }
        if delta == 0 {
            return;
        }

        // FMVSS 111: Reverse ALWAYS handles input before any overlay!
        if self.screen == Screen::Reverse {
            if !self.reverse.hw_engaged {
                self.ripple_energy = 1.0;
                self.reverse.steer_deg =
                    (self.reverse.steer_deg + (delta as f32) * 4.0).clamp(-32.0, 32.0);
                self.reverse.has_live_steering = true;
            }
            return;
        }

        // Step-3 pure-obsidian lifecycle op blocks navigation (only 0 ms Reverse preempts, #55)
        if self.is_lifecycle_op_blocking_input() {
            return;
        }

        // Reusable Zero-Box Confirmation Overlay captures Commander Rotate smoothly (Cancel <-> Action)
        if self.modals.is_open() {
            self.ripple_energy = 1.0;
            self.step_confirm_focus(delta);
            return;
        }

        // Commander turn dissolves Boot Veil to Home, EXCEPT ignore a stray 1-detent bump while
        // CarPlay is already actively handshaking in the dark (`carplay_live || pending_foreground`);
        // deliberate spins (`delta.abs() >= 2`), CommanderPush, hard keys, and touch still dismiss immediately!
        if self.boot_veil.is_active() && self.screen == Screen::Home {
            if (self.carplay_live || self.cp_launch.pending_foreground) && delta.abs() <= 1 {
                return;
            }
            self.dismiss_boot_veil_to_home(true, false);
            return;
        }

        match self.screen {
            Screen::Reverse | Screen::CarPlay => {}
            Screen::Home => self.rotate_home(delta),
            Screen::Maps => {
                self.cp_launch.pending_foreground = false;
                if self.map.pack_loaded {
                    self.ripple_energy = 1.0;
                    self.nudge_map_zoom(delta as f32);
                }
            }
            Screen::Vehicle => self.rotate_vehicle(delta),
            Screen::CarPlayStandby => self.rotate_carplay_standby(delta),
            Screen::Settings => self.rotate_settings(delta),
            Screen::Fm => self.rotate_fm(delta),
        }
    }

    fn rotate_home(&mut self, delta: i32) {
        self.home_drag.clear();
        if self.horizon.is_pairing_open() {
            // Calm Bluetooth pairing screen does not consume rotary scroll: zero BG pulse!
            return;
        }
        self.ripple_energy = 1.0;
        if self.horizon.is_device_horizon_open() {
            self.disarm_boot_auto_launch();
            self.cp_launch.pending_foreground = false;
            let max_idx = self.paired_devices.len() as i32; // includes "Pair Phone" stop
            let clamped = ((self.dev_idx as i32) + delta).clamp(0, max_idx) as usize;
            if clamped == self.dev_idx {
                self.springs.dev_pos_s.vel += (delta as f32) * 2.2;
            } else {
                self.dev_idx = clamped;
            }
            return;
        }
        let max_idx = HOME_ITEMS.len().saturating_sub(1) as i32;
        let clamped = ((self.home_idx as i32) + delta).clamp(0, max_idx) as usize;
        if clamped == self.home_idx {
            self.springs.home_scroll.vel += (delta as f32) * 2.4;
            self.springs.dot_lead.vel += (delta as f32) * 3.2;
        } else {
            self.home_idx = clamped;
            if self.home_idx != 0 {
                self.disarm_boot_auto_launch();
                self.cp_launch.pending_foreground = false;
            }
        }
    }

    fn rotate_vehicle(&mut self, delta: i32) {
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        self.ripple_energy = 1.0;
        match self.nav_stack.top() {
            NavRoute::VehicleWarningsList => {
                self.step_warnings_list(delta);
                return;
            }
            NavRoute::VehicleWarningDetail(_) => {
                self.step_warning_detail(delta);
                return;
            }
            _ => {}
        }
        match self.vehicle_app.zone {
            VehicleZone::Tabs => self.step_vehicle_tab(delta),
            VehicleZone::Actions => match self.vehicle_app.tab {
                VehicleTab::IEloop => {
                    self.vehicle_app.zone = VehicleZone::Tabs;
                }
                VehicleTab::Economy => match self.economy_display_mode() {
                    EconomyDisplayMode::SereneEmpty => {
                        self.vehicle_app.zone = VehicleZone::Tabs;
                        self.vehicle_app.action_idx = 0;
                    }
                    EconomyDisplayMode::SavedOnly => {
                        self.vehicle_app.action_idx = 1;
                    }
                    EconomyDisplayMode::Live => {
                        let max_a = (VehicleTab::Economy.action_count() - 1) as i32;
                        self.vehicle_app.action_idx =
                            ((self.vehicle_app.action_idx as i32) + delta).clamp(0, max_a) as usize;
                    }
                },
                VehicleTab::Maintenance => {
                    if self.vehicle_app.maint_editing {
                        let svc =
                            MaintenanceServiceId::from_index(self.vehicle_app.maint_focus_row);
                        let (rows, row_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
                        let row_idx = self
                            .vehicle_app
                            .maint_edit_row
                            .min(row_count.saturating_sub(1));
                        self.vehicle_app.maint_edit_row = row_idx;
                        if self.vehicle_app.maint_adjusting {
                            self.step_maint_slider(svc, rows[row_idx], delta);
                        } else {
                            let max_r = row_count.saturating_sub(1) as i32;
                            self.vehicle_app.maint_edit_row =
                                ((row_idx as i32) + delta).clamp(0, max_r) as usize;
                        }
                    } else {
                        let max_row = (crate::layout::VEHICLE_MAINT_ROW_COUNT - 1) as i32;
                        let clamped = ((self.vehicle_app.maint_focus_row as i32) + delta)
                            .clamp(0, max_row) as usize;
                        self.vehicle_app.maint_focus_row = clamped;
                        self.vehicle_app.action_idx = clamped;
                    }
                }
            },
        }
    }

    fn rotate_carplay_standby(&mut self, delta: i32) {
        if self.bt.standby_mode != StandbyMode::DeviceList {
            return;
        }
        self.ripple_energy = 1.0;
        let max_idx = self.paired_devices.len() as i32; // paired phones + "Pair New iPhone"
        let clamped = ((self.bt.standby_row_idx as i32) + delta).clamp(0, max_idx) as usize;
        if clamped == self.bt.standby_row_idx {
            self.springs.standby_row_y.vel += (delta as f32) * 145.0;
        } else {
            self.bt.standby_row_idx = clamped;
        }
    }

    fn rotate_settings(&mut self, delta: i32) {
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        self.set_scroll_inertia_vy = 0.0;
        if self.nav_stack.top() == NavRoute::SettingsDevWifiQr {
            return;
        }
        match self.set_zone {
            SettingsZone::Rail => {
                if self.settings.is_empty() {
                    return;
                }
                self.ripple_energy = 1.0;
                let max_cat = (self.settings.len() - 1) as i32;
                let clamped = ((self.set_cat_idx as i32) + delta).clamp(0, max_cat) as usize;
                if clamped == self.set_cat_idx {
                    self.springs.cat_x.vel += (delta as f32) * 320.0;
                } else {
                    self.collapse_expanded_phone(true);
                    self.settle_settings_sub_transition();
                    self.set_cat_idx = clamped;
                    self.set_row_idx = 0;
                    self.set_scroll_idx = 0;
                    self.sync_settings_scroll(true);
                    self.nav_stack
                        .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
                }
            }
            SettingsZone::Pane => {
                if self.bt.expanded_phone_idx.is_some() {
                    self.ripple_energy = 1.0;
                    self.bt.phone_inline_action =
                        ((self.bt.phone_inline_action as i32) + delta).clamp(0, 1) as usize;
                    return;
                }
                let row_len = self.active_settings_rows().len();
                if row_len == 0 {
                    return;
                }
                self.ripple_energy = 1.0;
                let layout = self.settings_list_layout();
                let max_row = (row_len - 1) as i32;
                let clamped = ((self.set_row_idx as i32) + delta).clamp(0, max_row) as usize;
                if clamped == self.set_row_idx {
                    let cur_row_y = layout.row_top + (self.set_row_idx as f32) * layout.row_pitch
                        - self.springs.set_scroll_y.v;
                    let target_row_y = layout.row_top
                        + (self.set_row_idx as f32) * layout.row_pitch
                        - self.springs.set_scroll_y.target;
                    let visible_band = (layout.row_top - 28.0)..=444.0;
                    if !visible_band.contains(&cur_row_y) && !visible_band.contains(&target_row_y) {
                        self.sync_settings_scroll(false);
                    } else {
                        self.springs.set_scroll_y.vel += (delta as f32) * 145.0;
                    }
                } else {
                    self.set_row_idx = clamped;
                    self.sync_settings_scroll(false);
                }
            }
            SettingsZone::Adjust => {
                let target = self.active_settings_target();
                let row_i = self.set_row_idx;
                let Some(row) = self.active_settings_rows().get(row_i).copied() else {
                    self.set_zone = SettingsZone::Pane;
                    return;
                };
                match row.kind {
                    SettingKind::Slider {
                        val,
                        step,
                        min,
                        max,
                        ..
                    } => {
                        self.ripple_energy = 1.0;
                        let new_val = (val + delta * step).clamp(min, max);
                        self.set_row_slider_in(target, row_i, new_val);
                    }
                    SettingKind::Cycle { options, idx } => {
                        self.ripple_energy = 1.0;
                        let len = options.len() as i32;
                        let new_idx = ((idx as i32) + delta).rem_euclid(len) as usize;
                        self.set_row_cycle_in(target, row_i, new_idx);
                    }
                    SettingKind::Toggle { .. }
                    | SettingKind::Action { .. }
                    | SettingKind::Info { .. } => {}
                }
            }
        }
    }

    fn rotate_fm(&mut self, delta: i32) {
        self.cp_launch.pending_foreground = false;
        if self.audio.source == AudioSource::Usb {
            if !self.usb_tracks.is_empty() {
                self.ripple_energy = 1.0;
                let len = self.usb_tracks.len() as i32;
                self.audio.usb_idx = ((self.audio.usb_idx as i32) + delta).rem_euclid(len) as usize;
                self.push_action(KodoAction::UsbSelectTrack(self.audio.usb_idx));
            }
        } else if !self.audio.fm_tuner_available {
        } else if self.audio.fm_mode == FmMode::Presets {
            self.ripple_energy = 1.0;
            let len = FM_PRESETS.len() as i32;
            self.audio.preset_idx =
                ((self.audio.preset_idx as i32) + delta).rem_euclid(len) as usize;
            self.set_tuned_freq(FM_PRESETS[self.audio.preset_idx].freq);
        } else {
            self.ripple_energy = 1.0;
            let mut f = ((self.audio.tuned_freq + (delta as f32) * 0.2) * 10.0).round() / 10.0;
            if f > 107.9 {
                f = 87.9;
            }
            if f < 87.9 {
                f = 107.9;
            }
            if let Some(m_idx) = FM_PRESETS.iter().position(|p| (p.freq - f).abs() < 0.06) {
                self.audio.preset_idx = m_idx;
            }
            self.set_tuned_freq(f);
        }
    }
}
