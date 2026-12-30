//! Spatial Device Horizon, In-Place Bluetooth Pairing, and inline Settings phone actions.

use super::super::nav::NavRoute;
use super::super::{
    BtPairingSession, HOME_STOP_CARPLAY, KodoAction, KodoEngine, PairingDismissHold,
    PairingExitTarget, PairingOrigin, Screen, SettingCategoryId, SettingsZone, StandbyMode,
};

impl KodoEngine {
    /// Drop smoothly below Home Stop 0's Curved Horizon into the Spatial Device Horizon (`dive_s -> 1.0`).
    pub(crate) fn open_device_horizon(&mut self) {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            return;
        }
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        self.home_idx = HOME_STOP_CARPLAY;
        self.horizon.open_devices();
        let idx = self.primary_display_device_index().unwrap_or(0);
        self.dev_idx = idx;
        self.springs.dev_pos_s.snap(idx as f32);
        self.springs.dive_s.target = 1.0;
        if self.springs.dive_s.v <= 0.18 {
            self.springs.pairing_morph_s.snap(0.0);
        } else {
            self.springs.pairing_morph_s.target = 0.0;
        }
        self.reconcile_pairing_dismiss_for_device_horizon();
    }

    /// Reconcile any active Home-horizon Pairing dismiss hold when opening or dragging the
    /// Spatial Device Horizon without clobbering `FromStandby` (separate `CarPlayStandby` plane)
    /// or dropping visual latch while Layer C is still visible (`dive_s > 0.18`).
    pub(crate) fn reconcile_pairing_dismiss_for_device_horizon(&mut self) {
        match self.bt.pairing_dismiss {
            PairingDismissHold::None | PairingDismissHold::FromStandby { .. } => {}
            PairingDismissHold::ToHome { session }
            | PairingDismissHold::ToDeviceHorizon { session }
            | PairingDismissHold::CrossScreen { session } => {
                if self.springs.dive_s.v <= 0.18 {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.pairing_morph_s.snap(0.0);
                } else {
                    self.bt.pairing_dismiss = PairingDismissHold::ToDeviceHorizon { session };
                    self.springs.pairing_morph_s.target = 0.0;
                }
            }
        }
    }

    /// Lift cleanly back out of Spatial Device Horizon / In-Place Pairing to Home Stop 0.
    pub(crate) fn close_device_horizon(&mut self, snap: bool) {
        self.horizon.close();
        if snap {
            if !matches!(
                self.bt.pairing_dismiss,
                PairingDismissHold::FromStandby { .. }
            ) {
                self.bt.pairing_dismiss = PairingDismissHold::None;
            }
            self.springs.dive_s.snap(0.0);
            self.springs.pairing_morph_s.snap(0.0);
        } else {
            if !matches!(
                self.bt.pairing_dismiss,
                PairingDismissHold::ToDeviceHorizon { .. } | PairingDismissHold::FromStandby { .. }
            ) {
                self.bt.pairing_dismiss = PairingDismissHold::None;
            }
            self.springs.dive_s.target = 0.0;
            self.springs.pairing_morph_s.target = 0.0;
        }
    }

    /// Dismiss Home Pairing directly to Home Stop 0 while holding `pairing_morph_s = 1.0`
    /// and latching `latched` so Layer B (Device Horizon) and gray/idle Pairing never flash.
    pub(crate) fn dismiss_pairing_to_home(&mut self, latched: BtPairingSession) {
        self.horizon.close();
        if self.springs.dive_s.v <= 0.01 {
            self.bt.pairing_dismiss = PairingDismissHold::None;
            self.springs.dive_s.snap(0.0);
            self.springs.pairing_morph_s.snap(0.0);
        } else {
            self.bt.pairing_dismiss = PairingDismissHold::ToHome { session: latched };
            self.springs.dive_s.target = 0.0;
            self.springs.pairing_morph_s.snap(1.0);
        }
    }

    /// Immediately clear any in-flight Pairing dismiss latch and snap its held springs
    /// (used for FMVSS 111 0 ms Reverse preemption and abrupt screen cuts).
    pub(crate) fn clear_pairing_dismiss_immediate(&mut self) {
        match self.bt.pairing_dismiss {
            PairingDismissHold::None => {}
            PairingDismissHold::ToHome { .. } | PairingDismissHold::CrossScreen { .. } => {
                self.bt.pairing_dismiss = PairingDismissHold::None;
                self.springs.dive_s.snap(0.0);
                self.springs.pairing_morph_s.snap(0.0);
            }
            PairingDismissHold::ToDeviceHorizon { .. } => {
                self.bt.pairing_dismiss = PairingDismissHold::None;
                self.springs.pairing_morph_s.snap(0.0);
            }
            PairingDismissHold::FromStandby { .. } => {
                self.bt.pairing_dismiss = PairingDismissHold::None;
            }
        }
    }

    /// Bloom the full-screen Bluetooth Pairing view right on the shared Curved Horizon (`y = 266`).
    /// Returns cleanly to `origin` (`Settings -> Phones`, Spatial Device Horizon, or `Home`) on Stop/Back.
    pub(crate) fn start_pairing_horizon(&mut self, origin: Screen, from_device_horizon: bool) {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            return;
        }
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        self.collapse_expanded_phone(true);
        self.bt.connecting_hold = None;
        self.bt.just_paired_hint = false;
        self.bt.pairing_dismiss = PairingDismissHold::None;
        let from_carplay_wifi =
            origin == Screen::Settings && self.nav_stack.top() == NavRoute::SettingsCarPlayWifi;
        let from_other_screen = self.screen != Screen::Home;
        if from_other_screen {
            self.go_screen(Screen::Home);
        }
        self.home_idx = HOME_STOP_CARPLAY;
        self.bt.pairing_origin_screen = origin;
        self.dev_idx = self.paired_devices.len();
        let pairing_origin = if from_carplay_wifi {
            PairingOrigin::SettingsCarPlayWifi
        } else {
            PairingOrigin::from_screen_and_horizon(origin, from_device_horizon)
        };
        self.horizon.open_pairing(pairing_origin);
        self.bt.pairing.start();
        if from_other_screen {
            self.springs.home_scroll.snap(0.0);
            self.springs.dev_pos_s.snap(self.dev_idx as f32);
            self.springs.dive_s.snap(1.0);
            self.springs.pairing_morph_s.snap(1.0);
        } else if !from_device_horizon
            && (self.springs.dive_s.v <= 0.18 || self.springs.pairing_morph_s.v >= 0.95)
        {
            if self.springs.dive_s.v <= 0.05 {
                self.springs.dev_pos_s.snap(self.dev_idx as f32);
            } else {
                self.springs.dev_pos_s.target = self.dev_idx as f32;
            }
            self.springs.pairing_morph_s.snap(1.0);
            self.springs.dive_s.target = 1.0;
        } else {
            self.springs.dev_pos_s.target = self.dev_idx as f32;
            self.springs.dive_s.target = 1.0;
            self.springs.pairing_morph_s.target = 1.0;
        }
        self.push_action(KodoAction::StartBtPairing);
        self.sync_frame_immediate();
    }

    /// Exit the bloomed Pairing Horizon cleanly back to `Settings -> Phones`, Spatial Device Horizon,
    /// or Home Stop 0, stopping 120 s Bluetooth discoverability immediately (WL1285Q coex #11).
    pub(crate) fn exit_pairing_horizon(&mut self) {
        self.exit_pairing_horizon_inner(true);
    }

    pub(crate) fn exit_pairing_horizon_inner(&mut self, emit_cancel: bool) {
        let latched = self.bt.pairing;
        if emit_cancel {
            self.stop_pairing_if_active();
        }
        self.bt.pairing.clear_silently();
        self.bt.pairing_origin_screen = Screen::Home;
        match self.horizon.exit_pairing(!self.paired_devices.is_empty()) {
            PairingExitTarget::Settings => {
                if self.springs.home_w.v <= 0.01 {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.dive_s.snap(0.0);
                    self.springs.pairing_morph_s.snap(0.0);
                } else {
                    self.bt.pairing_dismiss = PairingDismissHold::CrossScreen { session: latched };
                    self.springs.dive_s.target = 1.0;
                    self.springs.pairing_morph_s.target = 1.0;
                }
                if let Some(cp_idx) = self.category_index(SettingCategoryId::CarPlay) {
                    self.set_cat_idx = cp_idx;
                    self.set_zone = SettingsZone::Pane;
                    self.sync_settings_scroll(true);
                }
                self.go_screen(Screen::Settings);
            }
            PairingExitTarget::SettingsCarPlayWifi => {
                if self.springs.home_w.v <= 0.01 {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.dive_s.snap(0.0);
                    self.springs.pairing_morph_s.snap(0.0);
                } else {
                    self.bt.pairing_dismiss = PairingDismissHold::CrossScreen { session: latched };
                    self.springs.dive_s.target = 1.0;
                    self.springs.pairing_morph_s.target = 1.0;
                }
                if let Some(sys_idx) = self.category_index(SettingCategoryId::System) {
                    self.set_cat_idx = sys_idx;
                }
                self.nav_stack.reset_three_under_home(
                    NavRoute::Settings(SettingCategoryId::System),
                    NavRoute::SettingsWifi,
                    NavRoute::SettingsCarPlayWifi,
                );
                self.set_zone = SettingsZone::Pane;
                self.set_row_idx = 0;
                self.set_scroll_idx = 0;
                self.settle_settings_sub_transition();
                self.sync_settings_scroll(true);
                self.go_screen(Screen::Settings);
            }
            PairingExitTarget::DeviceHorizon => {
                self.dev_idx = self.dev_idx.min(self.paired_devices.len());
                self.springs.dive_s.target = 1.0;
                if self.springs.pairing_morph_s.v <= 0.01 {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.pairing_morph_s.snap(0.0);
                } else {
                    self.bt.pairing_dismiss =
                        PairingDismissHold::ToDeviceHorizon { session: latched };
                    self.springs.pairing_morph_s.target = 0.0;
                }
            }
            PairingExitTarget::Home => {
                self.dismiss_pairing_to_home(latched);
            }
        }
        self.sync_frame_immediate();
    }

    /// Expand a paired phone row inline inside `Settings -> Phones` (Connect/Disconnect | Forget).
    pub(crate) fn expand_settings_phone_row(&mut self, dev_idx: usize) {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            return;
        }
        if let Some(&dev) = self.paired_devices.get(dev_idx) {
            self.bt.expanded_phone_idx = Some(dev_idx);
            self.bt.expanded_phone_name = dev.name;
            self.bt.phone_inline_action = 0;
            self.springs.phone_inline_action_s.snap(0.0);
            self.springs.phone_expand_s.target = 1.0;
            self.sync_settings_scroll(false);
            self.sync_frame_immediate();
        }
    }

    /// Fold any inline-expanded phone row in `Settings -> Phones` smoothly shut.
    pub(crate) fn collapse_expanded_phone(&mut self, snap: bool) {
        let had = self.bt.expanded_phone_idx.is_some();
        self.bt.expanded_phone_idx = None;
        self.bt.expanded_phone_name.clear();
        self.bt.phone_inline_action = 0;
        if snap {
            self.springs.phone_expand_s.snap(0.0);
            self.springs.phone_inline_action_s.snap(0.0);
        } else {
            self.springs.phone_expand_s.target = 0.0;
        }
        if had && self.screen == Screen::Settings {
            self.sync_settings_scroll(snap);
        }
    }

    /// Execute the focused inline action (`0` = Connect/Disconnect/Cancel Connection, `1` = instant 1-push Forget).
    pub(crate) fn execute_expanded_phone_action(&mut self) {
        let Some(dev_idx) = self.bt.expanded_phone_idx else {
            return;
        };
        let Some(&dev) = self.paired_devices.get(dev_idx) else {
            self.collapse_expanded_phone(false);
            return;
        };
        if dev.name != self.bt.expanded_phone_name {
            self.collapse_expanded_phone(false);
            return;
        }
        if self.bt.phone_inline_action == 0 {
            if self.is_device_carplay_connected(dev_idx) {
                self.disconnect_paired_device(dev_idx);
            } else if self.is_device_carplay_connecting(dev_idx) {
                self.cancel_connecting_device();
            } else {
                self.initiate_connect_device(dev_idx, true);
            }
            self.collapse_expanded_phone(false);
        } else {
            self.forget_paired_device_immediate(dev_idx, dev.name);
        }
        self.sync_frame_immediate();
    }

    pub(crate) fn enter_carplay_standby(&mut self, force_pairing: bool) {
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        self.collapse_expanded_phone(true);
        self.bt.connecting_hold = None;
        self.bt.just_paired_hint = false;
        if !force_pairing && self.bt.carplay_fault.is_some() {
            self.bt.standby_mode = StandbyMode::Fault;
            self.bt.pairing_origin_screen = Screen::Home;
            self.go_screen(Screen::CarPlayStandby);
        } else {
            let origin = if self.screen == Screen::Settings {
                Screen::Settings
            } else {
                Screen::Home
            };
            self.start_pairing_horizon(origin, false);
        }
    }

    /// Exit the `Screen::CarPlayStandby` Pairing view cleanly back to its origin screen.
    pub(crate) fn exit_pairing_screen(&mut self) {
        let latched = self.bt.pairing;
        self.stop_pairing_if_active();
        self.bt.pairing.clear_silently();
        self.bt.pairing_dismiss = if self.springs.standby_w.v > 0.01 {
            PairingDismissHold::FromStandby { session: latched }
        } else {
            PairingDismissHold::None
        };
        let origin = self.bt.pairing_origin_screen;
        self.bt.pairing_origin_screen = Screen::Home;
        if origin == Screen::Settings {
            if self.nav_stack.top() == NavRoute::CarPlayStandby
                && self.nav_stack.parent() == Some(NavRoute::SettingsCarPlayWifi)
            {
                let _ = self.nav_stack.pop();
                self.settle_settings_sub_transition();
            }
            self.go_screen(Screen::Settings);
        } else {
            self.go_screen(Screen::Home);
        }
        self.sync_frame_immediate();
    }

    pub(crate) fn stop_pairing_if_active(&mut self) {
        if self.bt.pairing.stop_if_active() {
            self.push_action(KodoAction::CancelBtPairing { expired: false });
        }
    }
}
