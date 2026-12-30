//! Physical Commander hard-key routing (`Home`, `Nav`, `Music`, `Up`, `Down`, `Left`, `Right`).

use super::super::nav::NavRoute;
use super::super::{
    AudioSource, EconomyDisplayMode, HOME_STOP_CARPLAY, HOME_STOP_FM, HOME_STOP_MAPS,
    HOME_STOP_SETTINGS, HOME_STOP_VEHICLE, HardKey, KodoAction, KodoEngine, MapGuidanceUiState,
    Screen, SettingsZone, VehicleTab, VehicleZone,
};

impl KodoEngine {
    pub(crate) fn handle_key(&mut self, key: HardKey) {
        match key {
            HardKey::CommanderPush => self.cmd_push(),
            HardKey::Back => self.cmd_back(),
            HardKey::Home => self.key_home(),
            HardKey::Nav => self.key_nav(),
            HardKey::Music => self.key_music(),
            HardKey::Down => self.key_down(),
            HardKey::Up => self.key_up(),
            HardKey::Left => self.key_horizontal(-1),
            HardKey::Right => self.key_horizontal(1),
        }
    }

    fn key_home(&mut self) {
        if !self.sleep.is_awake() {
            self.set_awake(true);
            return;
        }
        if self.screen == Screen::Reverse {
            if !self.reverse.hw_engaged {
                let target = self.prev_screen;
                self.exit_reverse_to(target);
            }
            return;
        }
        if self.is_lifecycle_op_blocking_input() {
            return;
        }
        if self.modals.is_open() {
            self.cancel_confirm();
            return;
        }
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        if self.boot_veil.is_active() && self.screen == Screen::Home {
            self.dismiss_boot_veil_to_home(true, false);
            return;
        }
        match self.screen {
            Screen::CarPlay | Screen::CarPlayStandby => {
                self.home_idx = HOME_STOP_CARPLAY;
                self.go_screen(Screen::Home);
            }
            Screen::Home => {
                if self.horizon.is_pairing_open() {
                    let latched = self.bt.pairing;
                    self.stop_pairing_if_active();
                    self.bt.pairing.clear_silently();
                    self.bt.pairing_origin_screen = Screen::Home;
                    self.dismiss_pairing_to_home(latched);
                    self.home_idx = HOME_STOP_CARPLAY;
                } else if self.horizon.is_device_horizon_open() {
                    self.stop_pairing_if_active();
                    self.close_device_horizon(false);
                    self.home_idx = HOME_STOP_CARPLAY;
                } else if self.carplay_live && self.home_idx != HOME_STOP_SETTINGS {
                    self.go_screen(Screen::CarPlay);
                } else {
                    self.home_idx = HOME_STOP_CARPLAY;
                }
            }
            Screen::Fm => {
                self.home_idx = HOME_STOP_FM;
                self.go_screen(Screen::Home);
            }
            Screen::Maps => {
                self.home_idx = HOME_STOP_MAPS;
                self.go_screen(Screen::Home);
            }
            Screen::Vehicle => {
                self.home_idx = HOME_STOP_VEHICLE;
                self.go_screen(Screen::Home);
            }
            Screen::Settings => {
                self.home_idx = HOME_STOP_SETTINGS;
                self.go_screen(Screen::Home);
            }
            Screen::Reverse => {}
        }
    }

    /// Common wake / Reverse / lifecycle / modal / Boot-Veil gate for `Nav` and `Music` shortcut keys.
    /// Returns `true` if shortcut navigation may proceed.
    fn prepare_shortcut_hard_key(&mut self) -> bool {
        if !self.sleep.is_awake() {
            self.set_awake(true);
        }
        if self.screen == Screen::Reverse && self.reverse.hw_engaged {
            return false;
        }
        if self.is_lifecycle_op_blocking_input() {
            return false;
        }
        if self.modals.is_open() {
            let was_critical = self.modals.is_critical_active();
            self.cancel_confirm();
            if was_critical || self.modals.is_open() {
                return false;
            }
        }
        self.dismiss_boot_veil_to_home(true, false);
        self.disarm_boot_auto_launch();
        true
    }

    fn key_nav(&mut self) {
        if !self.prepare_shortcut_hard_key() {
            return;
        }
        let native_tbt_active = matches!(
            self.map.guidance_state,
            MapGuidanceUiState::Navigating | MapGuidanceUiState::OffRoute
        );
        if self.carplay_live && !native_tbt_active {
            if self.screen == Screen::Reverse {
                self.exit_reverse_to(Screen::CarPlay);
            } else {
                self.go_screen_silent(Screen::CarPlay);
            }
            self.push_action(KodoAction::FocusCarPlay {
                deep_link_maps: true,
            });
        } else {
            self.home_idx = HOME_STOP_MAPS;
            if self.screen == Screen::Reverse {
                self.exit_reverse_to(Screen::Maps);
            } else {
                self.go_screen(Screen::Maps);
            }
        }
    }

    fn key_music(&mut self) {
        if !self.prepare_shortcut_hard_key() {
            return;
        }
        if self.screen == Screen::Fm {
            let next = match self.audio.source {
                AudioSource::Fm => AudioSource::Usb,
                AudioSource::Usb => AudioSource::Fm,
            };
            self.set_audio_source(next);
        } else {
            self.go_screen(Screen::Fm);
        }
    }

    /// Common gate for directional bumps (`Up`, `Down`, `Left`, `Right`).
    /// Returns `true` if screen-specific directional routing should proceed.
    fn prepare_directional_key(&mut self, modal_delta: i32) -> bool {
        if !self.sleep.is_awake() {
            self.set_awake(true);
            return false;
        }
        if self.screen != Screen::Reverse && self.is_lifecycle_op_blocking_input() {
            return false;
        }
        if self.modals.is_open() && self.screen != Screen::Reverse {
            self.step_confirm_focus(modal_delta);
            return false;
        }
        if self.boot_veil.is_active() && self.screen == Screen::Home {
            self.dismiss_boot_veil_to_home(true, false);
            return false;
        }
        true
    }

    fn key_down(&mut self) {
        if !self.prepare_directional_key(1) {
            return;
        }
        if self.screen == Screen::Maps {
            if self.map.pack_loaded {
                self.apply_map_pan_screen_delta(0.0, -85.0);
            }
        } else if self.screen == Screen::Home {
            if self.horizon.is_device_horizon_open() {
                // Already dropped into Spatial Device / Pairing Horizon
            } else if self.home_idx == HOME_STOP_CARPLAY {
                if self.can_down_bump_devices() {
                    // Consistent Mazda Down-Bump grammar: drop smoothly into Spatial Device Horizon!
                    self.open_device_horizon();
                } else if self.paired_devices.is_empty() {
                    self.start_pairing_horizon(Screen::Home, false);
                }
                // 1 phone paired: stay cleanly collapsed (no unnecessary drawer!)
            } else {
                self.cmd_rotate(1);
            }
        } else if self.screen == Screen::Settings
            && self.nav_stack.top() == NavRoute::SettingsDevWifiQr
        {
            // Single focused bottom action ("Cancel" / "Done") on QR screen
        } else if self.screen == Screen::Settings && self.set_zone == SettingsZone::Rail {
            self.disarm_boot_auto_launch();
            self.set_zone = SettingsZone::Pane;
            self.set_row_idx = 0;
            self.set_scroll_idx = 0;
            self.sync_settings_scroll(false);
        } else if self.screen == Screen::Settings && self.bt.expanded_phone_idx.is_some() {
            // Stay focused on inline action strip while expanded
        } else if self.screen == Screen::Vehicle {
            match self.nav_stack.top() {
                NavRoute::VehicleWarningsList => self.step_warnings_list(1),
                NavRoute::VehicleWarningDetail(_) => self.step_warning_detail(1),
                _ if self.vehicle_app.zone == VehicleZone::Tabs => {
                    self.enter_vehicle_actions_from_tabs();
                }
                _ if !self.vehicle_app.maint_adjusting => self.cmd_rotate(1),
                _ => {}
            }
        } else {
            self.cmd_rotate(1);
        }
    }

    fn key_up(&mut self) {
        if !self.prepare_directional_key(-1) {
            return;
        }
        if self.screen == Screen::Maps {
            if self.map.pack_loaded {
                self.apply_map_pan_screen_delta(0.0, 85.0);
            }
        } else if self.screen == Screen::Home && self.horizon.is_pairing_open() {
            self.exit_pairing_horizon();
        } else if self.screen == Screen::Home && self.horizon.is_device_horizon_open() {
            // Consistent Mazda Up-Bump grammar: lift smoothly back up to Home above Horizon!
            self.close_device_horizon(false);
        } else if self.screen == Screen::Settings
            && self.nav_stack.top() == NavRoute::SettingsDevWifiQr
        {
            // Single focused bottom action ("Cancel" / "Done") on QR screen
        } else if self.screen == Screen::Settings && self.bt.expanded_phone_idx.is_some() {
            self.collapse_expanded_phone(false);
        } else if self.screen == Screen::Settings
            && !self.is_settings_subpage()
            && self.set_zone == SettingsZone::Pane
            && self.set_row_idx == 0
        {
            self.set_zone = SettingsZone::Rail;
        } else if self.screen == Screen::Vehicle {
            self.key_up_vehicle();
        } else {
            self.cmd_rotate(-1);
        }
    }

    fn key_up_vehicle(&mut self) {
        match self.nav_stack.top() {
            NavRoute::VehicleWarningsList => self.step_warnings_list(-1),
            NavRoute::VehicleWarningDetail(_) => self.step_warning_detail(-1),
            _ if self.vehicle_app.zone == VehicleZone::Actions => {
                if self.vehicle_app.tab == VehicleTab::Maintenance && self.vehicle_app.maint_editing
                {
                    if self.vehicle_app.maint_adjusting {
                        self.vehicle_app.maint_adjusting = false;
                    } else if self.vehicle_app.maint_edit_row == 0 {
                        self.close_vehicle_maint_detail();
                    } else {
                        self.vehicle_app.maint_edit_row -= 1;
                    }
                } else if self.vehicle_app.tab == VehicleTab::Maintenance {
                    if self.vehicle_app.maint_focus_row == 0 {
                        self.vehicle_app.zone = VehicleZone::Tabs;
                    } else {
                        self.vehicle_app.maint_focus_row -= 1;
                        self.vehicle_app.action_idx = self.vehicle_app.maint_focus_row;
                    }
                } else if self.vehicle_app.tab == VehicleTab::Economy {
                    match self.economy_display_mode() {
                        EconomyDisplayMode::SereneEmpty | EconomyDisplayMode::SavedOnly => {
                            self.vehicle_app.zone = VehicleZone::Tabs;
                            self.vehicle_app.action_idx = 0;
                        }
                        EconomyDisplayMode::Live => {
                            if self.vehicle_app.action_idx == 0 {
                                self.vehicle_app.zone = VehicleZone::Tabs;
                            } else {
                                self.vehicle_app.action_idx -= 1;
                            }
                        }
                    }
                } else if self.vehicle_app.action_idx == 0 {
                    self.vehicle_app.zone = VehicleZone::Tabs;
                } else {
                    self.vehicle_app.action_idx -= 1;
                }
            }
            _ => {}
        }
    }

    fn key_horizontal(&mut self, delta: i32) {
        if !self.prepare_directional_key(delta) {
            return;
        }
        if self.screen == Screen::Maps {
            if self.map.pack_loaded {
                self.apply_map_pan_screen_delta(-85.0 * (delta as f32), 0.0);
            }
        } else if self.screen == Screen::Settings {
            if self.is_settings_subpage() {
                if self.set_zone == SettingsZone::Adjust {
                    self.cmd_rotate(delta);
                }
            } else {
                self.step_settings_category(delta);
            }
        } else if self.screen == Screen::Vehicle {
            match self.nav_stack.top() {
                NavRoute::VehicleWarningDetail(_) => self.step_warning_detail(delta),
                NavRoute::VehicleWarningsList => {}
                _ => self.step_vehicle_tab(delta),
            }
        } else {
            self.cmd_rotate(delta);
        }
    }
}
