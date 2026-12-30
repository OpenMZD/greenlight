//! Hierarchical Back router, Settings category stepping, and audio stream volume accessors.

mod hard_keys;
mod push;
mod rotate;
mod vehicle;

use super::nav::NavRoute;
use super::{
    AudioSource, AudioStream, FmMode, HOME_STOP_MAPS, HOME_STOP_VEHICLE, KodoEngine, Screen,
    SettingsZone, StandbyMode, VehicleTab, VehicleZone,
};

impl KodoEngine {
    /// Hierarchical Back router for physical `HardKey::Back` (lifts focus `Pane -> Rail` in
    /// Settings and `Actions -> Tabs` in Vehicle before leaving to Home).
    pub(crate) fn navigate_back(&mut self) {
        self.navigate_back_inner(true);
    }

    /// Top-left `<` touch chevron router (1-tap exit to Home on root Settings/Vehicle while
    /// preserving identical inner-route/modal/adjust unwinding everywhere else).
    pub(crate) fn touch_top_back(&mut self) {
        self.navigate_back_inner(false);
    }

    fn navigate_back_inner(&mut self, lift_tab_focus: bool) {
        if !self.sleep.is_awake() {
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
            self.try_dismiss_lifecycle_failure();
            return;
        }
        if self.modals.is_open() {
            self.cancel_confirm();
            return;
        }
        if self.boot_veil.is_active() && self.screen == Screen::Home {
            self.dismiss_boot_veil_to_home(true, false);
            return;
        }
        match self.nav_stack.top() {
            NavRoute::CarPlayStandby => self.navigate_back_carplay_standby(),
            NavRoute::SettingsDevWifiQr => self.close_dev_wifi_qr(None),
            NavRoute::SettingsCarPlayWifi => self.navigate_back_carplay_wifi(),
            NavRoute::SettingsWifi => {
                self.set_scroll_inertia_vy = 0.0;
                self.close_wifi_and_updates();
            }
            NavRoute::SettingsDeveloper => {
                self.set_scroll_inertia_vy = 0.0;
                self.close_developer_options();
            }
            NavRoute::SettingsGroup(_) => {
                self.set_scroll_inertia_vy = 0.0;
                if self.set_zone == SettingsZone::Adjust {
                    self.set_zone = SettingsZone::Pane;
                } else {
                    self.close_vehicle_settings_group();
                }
            }
            NavRoute::Settings(_) => {
                self.set_scroll_inertia_vy = 0.0;
                if self.bt.expanded_phone_idx.is_some() {
                    self.collapse_expanded_phone(false);
                    return;
                }
                if self.set_zone == SettingsZone::Adjust {
                    self.set_zone = SettingsZone::Pane;
                    return;
                }
                if lift_tab_focus && self.set_zone == SettingsZone::Pane {
                    self.set_zone = SettingsZone::Rail;
                    return;
                }
                let _ = self.nav_stack.pop();
                self.go_screen(Screen::Home);
            }
            NavRoute::Maps => {
                if self.map.pack_loaded && self.map.panned {
                    self.recenter_map();
                } else {
                    self.home_idx = HOME_STOP_MAPS;
                    let _ = self.nav_stack.pop();
                    self.go_screen(Screen::Home);
                }
            }
            NavRoute::VehicleWarningDetail(_) => {
                self.warnings.detail_id = None;
                let _ = self.nav_stack.pop();
            }
            NavRoute::VehicleWarningsList => {
                self.warnings.detail_id = None;
                self.vehicle_app.tab = VehicleTab::Maintenance;
                self.vehicle_app.zone = VehicleZone::Actions;
                self.vehicle_app.maint_focus_row = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
                self.vehicle_app.action_idx = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
                let _ = self.nav_stack.pop();
            }
            NavRoute::VehicleMaintDetail(_) => {
                if self.vehicle_app.maint_adjusting {
                    self.vehicle_app.maint_adjusting = false;
                } else {
                    self.close_vehicle_maint_detail();
                }
            }
            NavRoute::Vehicle(_) => {
                if lift_tab_focus && self.vehicle_app.zone == VehicleZone::Actions {
                    self.vehicle_app.zone = VehicleZone::Tabs;
                    return;
                }
                self.home_idx = HOME_STOP_VEHICLE;
                let _ = self.nav_stack.pop();
                self.go_screen(Screen::Home);
            }
            NavRoute::Fm => {
                if self.audio.source == AudioSource::Fm && self.audio.fm_mode == FmMode::FineTune {
                    self.audio.fm_mode = FmMode::Presets;
                } else {
                    let _ = self.nav_stack.pop();
                    self.go_screen(Screen::Home);
                }
            }
            NavRoute::Home => {
                if self.horizon.is_pairing_open() {
                    self.exit_pairing_horizon();
                } else if self.horizon.is_device_horizon_open() {
                    self.close_device_horizon(false);
                } else if self.carplay_live {
                    // CarPlay-Primary Spatial Model: Backing out from Native Home returns directly to CarPlay.
                    self.go_screen(Screen::CarPlay);
                } else {
                    self.springs.cam_z.vel -= 1.2;
                }
            }
            NavRoute::CarPlay => {}
        }
    }

    fn navigate_back_carplay_standby(&mut self) {
        if self.bt.standby_mode == StandbyMode::Pairing {
            self.exit_pairing_screen();
            return;
        }
        if self.bt.standby_mode == StandbyMode::DeviceList && self.cancel_connecting_device() {
            return;
        }
        self.stop_pairing_if_active();
        let _ = self.nav_stack.pop();
        match self.nav_stack.top() {
            NavRoute::Settings(cat_id) => {
                if let Some(idx) = self.category_index(cat_id) {
                    self.set_cat_idx = idx;
                }
                self.go_screen(Screen::Settings);
            }
            NavRoute::SettingsCarPlayWifi => {
                self.settle_settings_sub_transition();
                self.go_screen(Screen::Settings);
            }
            _ => self.go_screen(Screen::Home),
        }
    }

    fn navigate_back_carplay_wifi(&mut self) {
        self.set_scroll_inertia_vy = 0.0;
        if self.bt.expanded_phone_idx.is_some() {
            self.collapse_expanded_phone(false);
            return;
        }
        if self.set_zone == SettingsZone::Adjust {
            self.set_zone = SettingsZone::Pane;
            return;
        }
        self.close_phones_from_wifi();
    }

    pub(crate) fn cmd_back(&mut self) {
        self.navigate_back();
    }

    /// Switch Settings category tabs via Commander Left/Right bump regardless of scroll position or
    /// `Rail`/`Pane`/`Adjust` zone (clamped at ends, zero wrap-around, auto-exits `Adjust` and
    /// collapses any inline-expanded phone row while preserving `Rail` vs `Pane` browse context).
    pub(super) fn step_settings_category(&mut self, delta: i32) {
        if self.settings.is_empty() || delta == 0 || self.is_settings_subpage() {
            return;
        }
        self.ripple_energy = 1.0;
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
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
            if self.set_zone == SettingsZone::Adjust {
                self.set_zone = SettingsZone::Pane;
            }
            self.sync_settings_scroll(true);
            self.nav_stack
                .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
        }
    }

    pub(crate) fn stream_volume(&self, stream: AudioStream) -> u8 {
        match stream {
            AudioStream::Music => self.vol.music,
            AudioStream::Nav => self.vol.nav,
            AudioStream::Phone => self.vol.phone,
        }
    }

    pub(crate) fn set_stream_volume(&mut self, stream: AudioStream, level: u8) {
        match stream {
            AudioStream::Music => self.vol.music = level,
            AudioStream::Nav => self.vol.nav = level,
            AudioStream::Phone => self.vol.phone = level,
        }
    }
}
