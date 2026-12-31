//! Commander center-push per-screen activation (`cmd_push`).

use super::super::nav::NavRoute;
use super::super::{
    AudioSource, EconomyDisplayMode, FM_PRESETS, FmMode, HOME_STOP_CARPLAY, HOME_STOP_FM,
    HOME_STOP_MAPS, HOME_STOP_SETTINGS, HOME_STOP_VEHICLE, KodoAction, KodoEngine,
    LifecycleOpState, MaintenanceServiceId, Screen, SettingKind, SettingsRowAction, SettingsZone,
    StandbyMode, VehicleTab, VehicleZone,
};

impl KodoEngine {
    pub(crate) fn cmd_push(&mut self) {
        if !self.sleep.is_awake() {
            self.set_awake(true);
            return;
        }
        if self.screen == Screen::Reverse {
            return;
        }
        if self.is_lifecycle_op_blocking_input() {
            if matches!(self.lifecycle.op_state, LifecycleOpState::Failed { .. }) {
                self.ripple_energy = 1.0;
            }
            self.try_dismiss_lifecycle_failure();
            return;
        }
        if self.modals.is_open() {
            self.ripple_energy = 1.0;
            self.confirm_focused_overlay();
            return;
        }
        // Commander push while on Boot Veil cleanly reveals Greenlight Home (no blind click!).
        if self.boot_veil.is_active() && self.screen == Screen::Home {
            self.dismiss_boot_veil_to_home(true, false);
            return;
        }

        self.ripple_energy = 1.0;
        match self.screen {
            Screen::Reverse => {}
            Screen::CarPlay => {
                self.disarm_boot_auto_launch();
                self.go_screen(Screen::Home);
            }
            Screen::Home => self.push_home(),
            Screen::Maps => {
                if self.map.pack_loaded {
                    if self.map.panned {
                        self.recenter_map();
                    } else {
                        self.toggle_map_orientation();
                    }
                }
            }
            Screen::Vehicle => self.push_vehicle(),
            Screen::CarPlayStandby => self.push_carplay_standby(),
            Screen::Settings => self.push_settings(),
            Screen::Fm => self.push_fm(),
        }
    }

    fn push_home(&mut self) {
        if self.horizon.is_pairing_open() {
            if self.bt.pairing.is_active() {
                self.exit_pairing_horizon();
            } else {
                // Expired / paused -> "Pair Again"
                self.bt.pairing.start();
                self.push_action(KodoAction::StartBtPairing);
            }
            return;
        }
        if self.horizon.is_device_horizon_open() {
            if self.dev_idx >= self.paired_devices.len() {
                // Focused on "Pair Phone" stop -> bloom Pairing right in place on same Horizon!
                self.start_pairing_horizon(Screen::Home, true);
            } else if self.is_device_carplay_connected(self.dev_idx) {
                self.close_device_horizon(false);
                self.go_screen(Screen::CarPlay);
            } else if self.is_device_carplay_connecting(self.dev_idx) {
                self.cancel_connecting_device();
            } else {
                // 1-step seamless phone switch (daemon sends ConnectSession to cprxd)
                self.initiate_connect_device(self.dev_idx, true);
            }
            return;
        }
        match self.home_idx {
            HOME_STOP_CARPLAY => {
                if !self.carplay_live && self.bt.carplay_fault.is_some() {
                    self.enter_carplay_standby(false);
                } else if self.carplay_live {
                    self.go_screen(Screen::CarPlay);
                } else if self.paired_devices.is_empty() {
                    // 0 phones paired -> immediately enters Pairing Horizon!
                    self.start_pairing_horizon(Screen::Home, false);
                } else {
                    // 1+ phones paired -> ALWAYS connects primary displayed phone directly!
                    // (NEVER opens submenu — ONLY Mazda physical Down-Bump opens Device Horizon!)
                    let idx = self.primary_display_device_index().unwrap_or(0);
                    if self.is_device_carplay_connecting(idx) {
                        self.cp_launch.explicit_launch_pending = true;
                    } else {
                        self.initiate_connect_device(idx, true);
                    }
                }
            }
            HOME_STOP_FM => {
                self.disarm_boot_auto_launch();
                self.go_screen(Screen::Fm);
            }
            HOME_STOP_MAPS => {
                self.disarm_boot_auto_launch();
                self.go_screen(Screen::Maps);
            }
            HOME_STOP_VEHICLE => {
                self.disarm_boot_auto_launch();
                self.vehicle_app.zone = VehicleZone::Tabs;
                self.vehicle_app.action_idx = 0;
                self.vehicle_app.maint_editing = false;
                self.vehicle_app.maint_adjusting = false;
                self.ensure_valid_vehicle_tab(true);
                self.go_screen(Screen::Vehicle);
            }
            HOME_STOP_SETTINGS => {
                self.disarm_boot_auto_launch();
                self.set_zone = SettingsZone::Rail;
                self.go_screen(Screen::Settings);
            }
            _ => {}
        }
    }

    fn push_vehicle(&mut self) {
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        match self.nav_stack.top() {
            NavRoute::VehicleWarningsList => {
                let snap = self.warnings.snapshot();
                if let Some(&id) = snap.as_slice().get(snap.list_idx) {
                    self.open_vehicle_warning_detail(id);
                }
                return;
            }
            NavRoute::VehicleWarningDetail(_) => return,
            _ => {}
        }
        match self.vehicle_app.zone {
            VehicleZone::Tabs => self.enter_vehicle_actions_from_tabs(),
            VehicleZone::Actions => match self.vehicle_app.tab {
                VehicleTab::IEloop => self.vehicle_app.zone = VehicleZone::Tabs,
                VehicleTab::Economy => match self.economy_display_mode() {
                    EconomyDisplayMode::SereneEmpty => {
                        self.vehicle_app.zone = VehicleZone::Tabs;
                        self.vehicle_app.action_idx = 0;
                    }
                    EconomyDisplayMode::SavedOnly => {
                        self.vehicle_app.action_idx = 1;
                        self.request_vehicle_avg_fuel_reset();
                    }
                    EconomyDisplayMode::Live => {
                        if self.vehicle_app.action_idx == 0 {
                            self.toggle_vehicle_eco_chart_view();
                        } else {
                            self.request_vehicle_avg_fuel_reset();
                        }
                    }
                },
                VehicleTab::Maintenance => {
                    if !self.vehicle_app.maint_editing {
                        if self.vehicle_app.maint_focus_row
                            == crate::layout::VEHICLE_MAINT_WARNINGS_ROW
                        {
                            self.open_vehicle_warnings_list();
                        } else {
                            let svc =
                                MaintenanceServiceId::from_index(self.vehicle_app.maint_focus_row);
                            self.open_vehicle_maint_detail(svc);
                        }
                    } else if self.vehicle_app.maint_adjusting {
                        self.vehicle_app.maint_adjusting = false;
                    } else {
                        let svc =
                            MaintenanceServiceId::from_index(self.vehicle_app.maint_focus_row);
                        self.activate_maint_edit_row(svc, self.vehicle_app.maint_edit_row);
                    }
                }
            },
        }
    }

    fn push_carplay_standby(&mut self) {
        match self.bt.standby_mode {
            StandbyMode::Pairing => {
                if self.bt.pairing.is_active() {
                    self.exit_pairing_screen();
                } else {
                    // Expired / paused -> "Pair Again"
                    self.bt.pairing.start();
                    self.push_action(KodoAction::StartBtPairing);
                }
            }
            StandbyMode::DeviceList => {
                let row_i = self.bt.standby_row_idx;
                if row_i < self.paired_devices.len() {
                    if self.is_device_carplay_connecting(row_i) {
                        self.cancel_connecting_device();
                    } else if self.is_device_carplay_connected(row_i) {
                        self.go_screen(Screen::CarPlay);
                    } else {
                        self.initiate_connect_device(row_i, true);
                    }
                } else {
                    self.start_pairing_horizon(Screen::Home, false);
                }
            }
            StandbyMode::Fault => {
                // Focused action: "Retry CarPlay"
                self.bt.carplay_fault = None;
                self.push_action(KodoAction::RetryCarPlay);
                if self.paired_devices.is_empty() {
                    self.start_pairing_horizon(Screen::Home, false);
                } else {
                    self.home_idx = HOME_STOP_CARPLAY;
                    self.go_screen(Screen::Home);
                }
            }
        }
    }

    fn push_settings(&mut self) {
        self.set_scroll_inertia_vy = 0.0;
        if self.nav_stack.top() == super::super::nav::NavRoute::SettingsDevWifiQr {
            self.close_dev_wifi_qr(None);
            return;
        }
        match self.set_zone {
            SettingsZone::Rail => {
                self.set_zone = SettingsZone::Pane;
                self.set_row_idx = 0;
                self.set_scroll_idx = 0;
                self.sync_settings_scroll(false);
            }
            SettingsZone::Pane => {
                if self.bt.expanded_phone_idx.is_some() {
                    self.execute_expanded_phone_action();
                    return;
                }
                let layout = self.settings_list_layout();
                let cur_row_y = layout.row_top + (self.set_row_idx as f32) * layout.row_pitch
                    - self.springs.set_scroll_y.v;
                let target_row_y = layout.row_top + (self.set_row_idx as f32) * layout.row_pitch
                    - self.springs.set_scroll_y.target;
                let visible_band = (layout.row_top - 28.0)..=444.0;
                // If the driver touch-scrolled the highlighted row off-screen (and no scroll
                // animation is already bringing it back), Commander Push brings it into view
                // rather than blindly toggling an invisible setting!
                if !visible_band.contains(&cur_row_y) && !visible_band.contains(&target_row_y) {
                    self.sync_settings_scroll(false);
                    return;
                }
                let target = self.active_settings_target();
                let row_i = self.set_row_idx;
                let Some(row) = self.active_settings_rows().get(row_i).copied() else {
                    return;
                };
                match row.kind {
                    SettingKind::Toggle { on } => self.set_row_toggle_in(target, row_i, !on),
                    SettingKind::Slider { .. } | SettingKind::Cycle { .. } => {
                        if let Some(badge) = self.setting_row_disabled_badge(row.id) {
                            self.set_status_notice_for(
                                Self::vehicle_setting_block_notice(row.id, badge),
                                3.0,
                            );
                        } else {
                            self.set_zone = SettingsZone::Adjust;
                        }
                    }
                    SettingKind::Action { action, .. } => {
                        if let SettingsRowAction::ConnectPairedDevice(dev_idx) = action {
                            // Zero-CRUD Inline Expansion (Connect/Disconnect | instant 1-push Forget)
                            self.expand_settings_phone_row(dev_idx);
                        } else {
                            self.activate_settings_action(action);
                        }
                    }
                    SettingKind::Info { .. } => {
                        if row.id == super::super::data::SettingRowId::SystemOsVersion {
                            self.on_system_os_version_tap();
                        }
                    }
                }
            }
            SettingsZone::Adjust => self.set_zone = SettingsZone::Pane,
        }
    }

    fn push_fm(&mut self) {
        self.cp_launch.pending_foreground = false;
        if self.audio.source == AudioSource::Usb {
            if !self.usb_tracks.is_empty() {
                self.audio.usb_playing = !self.audio.usb_playing;
                self.push_action(KodoAction::UsbSetPlaying(self.audio.usb_playing));
            }
            return;
        }
        if !self.audio.fm_tuner_available {
            return;
        }
        self.audio.fm_mode = match self.audio.fm_mode {
            FmMode::Presets => FmMode::FineTune,
            FmMode::FineTune => {
                if let Some(m_idx) = FM_PRESETS
                    .iter()
                    .position(|p| (p.freq - self.audio.tuned_freq).abs() < 0.06)
                {
                    self.audio.preset_idx = m_idx;
                } else {
                    self.set_tuned_freq(FM_PRESETS[self.audio.preset_idx].freq);
                }
                FmMode::Presets
            }
        };
    }
}
