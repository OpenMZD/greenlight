//! Zero-SD dual-boot lifecycle state, safety interlocks, and maintenance reset specs (#28, #29, #54, #55).

mod modals;
mod warnings_nav;

use mzd_protocol::{IgnitionState, MaintenanceAction, VehicleGear, VehicleSettingKey};

use super::{
    ConfirmKind, InterlockBlockReason, KodoAction, KodoEngine, LifecycleOpKind, LifecycleOpState,
    MaintenanceServiceId, Screen, SettingRowId, SystemLifecycleUiState, UsbKeyKind, UsbOsBundleUi,
    VehicleTab,
};

impl KodoEngine {
    /// Read-only view of the active Zero-SD dual-boot, uninstall & USB Key lifecycle state (#55).
    pub fn system_lifecycle(&self) -> SystemLifecycleUiState {
        self.lifecycle
    }

    /// Active safety interlock block reason for `op`, or `None` if safely permitted (#54, #55).
    pub fn effective_interlock_block(&self, op: LifecycleOpKind) -> Option<InterlockBlockReason> {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            return Some(InterlockBlockReason::ReverseEngaged);
        }
        if let Some(reason) = self.lifecycle.safety.block {
            let applies = match reason {
                // BackupUnverified blocks Uninstall unconditionally and RebootToStock on Direct-IBC
                // (never blocks USB Update recovery or entering standalone `mzd-boot` Boot Options).
                InterlockBlockReason::BackupUnverified => {
                    op == LifecycleOpKind::Uninstall
                        || (op == LifecycleOpKind::RebootToStock
                            && self.lifecycle.direct_ibc_installed)
                }
                // LowBattery blocks flash-writing ops (Uninstall / USB Update); one-shot reboot
                // and entering standalone `mzd-boot` Boot Options do not write eMMC.
                InterlockBlockReason::LowBattery => !matches!(
                    op,
                    LifecycleOpKind::RebootToStock | LifecycleOpKind::BootOptions
                ),
                _ => true,
            };
            if applies {
                return Some(reason);
            }
        }
        if self.lifecycle.is_moving_or_unparked() {
            return Some(if self.lifecycle.safety.speed_kph_x10 > 0 {
                InterlockBlockReason::VehicleMoving
            } else {
                InterlockBlockReason::NotParked
            });
        }
        None
    }

    /// Active safety interlock block for the native Kodo USB OS bundle modal (`Try` vs `Install`).
    ///
    /// Matches Layer-1 `interlock_block(require_battery)`: Reverse, moving/unparked, ACC off,
    /// stale telemetry, and Busy block both `Try` and `Install`; `LowBattery` blocks permanent
    /// `Install` only (RAM-only `Try` does not write eMMC).
    pub fn effective_usb_bundle_interlock_block(
        &self,
        is_install: bool,
    ) -> Option<InterlockBlockReason> {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            return Some(InterlockBlockReason::ReverseEngaged);
        }
        if let Some(reason) = self.lifecycle.safety.block {
            let applies = match reason {
                InterlockBlockReason::BackupUnverified => false,
                InterlockBlockReason::LowBattery => is_install,
                _ => true,
            };
            if applies {
                return Some(reason);
            }
        }
        if self.lifecycle.is_moving_or_unparked() {
            return Some(if self.lifecycle.safety.speed_kph_x10 > 0 {
                InterlockBlockReason::VehicleMoving
            } else {
                InterlockBlockReason::NotParked
            });
        }
        None
    }

    /// Update live verified USB OS bundle state from Layer-1 `EvtUsbBundleReady` (`0x0015`).
    pub fn set_usb_os_bundle(&mut self, next: Option<UsbOsBundleUi>) {
        let prev = self.usb_prompts.os_bundle;
        self.usb_prompts.os_bundle = next;
        match next {
            None => {
                // Auto-dismiss at 0 ms on USB removal (`present == false`).
                self.usb_prompts.os_bundle_dismissed_fp = None;
                self.modals
                    .dismiss_matching(|k| matches!(k, ConfirmKind::UsbOsBundlePrompt { .. }));
            }
            Some(bundle) => {
                let swapped_bundle = prev.is_some_and(|p| p.fingerprint != bundle.fingerprint);
                if swapped_bundle {
                    self.usb_prompts.os_bundle_dismissed_fp = None;
                    self.modals
                        .dismiss_matching(|k| matches!(k, ConfirmKind::UsbOsBundlePrompt { .. }));
                } else if matches!(
                    self.modals.active(),
                    Some(ConfirmKind::UsbOsBundlePrompt { .. })
                ) && prev != Some(bundle)
                {
                    // Refresh live metadata (e.g. `can_install` flipped) safely with `Cancel` default.
                    self.open_confirm(ConfirmKind::UsbOsBundlePrompt { bundle });
                    return;
                } else if prev != Some(bundle) {
                    self.modals.refresh_paused(
                        |k| matches!(k, ConfirmKind::UsbOsBundlePrompt { .. }),
                        ConfirmKind::UsbOsBundlePrompt { bundle },
                    );
                }
                self.maybe_present_usb_os_bundle_prompt();
            }
        }
        self.sync_frame_immediate();
    }

    /// Update live vehicle speed (`0.1 km/h`) from `/run/mzd/state.shm` or `EvtVehicle`.
    /// Immediately hides/blocks USB OS prompts whenever `speed_kph_x10 > 0`.
    pub fn set_vehicle_speed_kph_x10(&mut self, speed_kph_x10: u16) {
        self.lifecycle.safety.speed_kph_x10 = speed_kph_x10;
        self.vehicle_app.tel.speed_kph_x10 = speed_kph_x10;
        if speed_kph_x10 > 0 {
            self.handle_dev_motion_interlock();
            self.modals.dismiss_matching(|k| {
                matches!(
                    k,
                    ConfirmKind::UsbOsBundlePrompt { .. }
                        | ConfirmKind::UsbKeyPrompt { .. }
                        | ConfirmKind::UsbUpdateConfirm { .. }
                        | ConfirmKind::MaintenanceReset { .. }
                )
            });
        } else {
            self.maybe_present_usb_os_bundle_prompt();
        }
        self.sync_frame_immediate();
    }

    /// Open the native Kodo USB OS bundle modal when a verified bundle is plugged in, not yet
    /// dismissed, not already running in live-USB Try mode, vehicle is safely stationary/parked,
    /// not in Reverse, awake, and no higher-priority confirm or lifecycle operation is active.
    pub(crate) fn maybe_present_usb_os_bundle_prompt(&mut self) {
        if self.lifecycle.live_usb_try {
            return;
        }
        let Some(bundle) = self.usb_prompts.os_bundle else {
            return;
        };
        if self.usb_prompts.os_bundle_dismissed_fp == Some(bundle.fingerprint) {
            return;
        }
        if self.reverse.hw_engaged
            || self.screen == Screen::Reverse
            || !self.sleep.is_awake()
            || self.modals.is_open()
            || !matches!(self.lifecycle.op_state, LifecycleOpState::Idle)
            || self.effective_usb_bundle_interlock_block(false).is_some()
        {
            return;
        }
        self.open_confirm(ConfirmKind::UsbOsBundlePrompt { bundle });
    }

    /// True when vehicle motion or gear state violates Layer-1's parked safety gate
    /// (`speed_kph_x10 > 0`, `Drive`/`Low`/`Reverse`, or `lifecycle.is_moving_or_unparked()`).
    pub(crate) fn is_vehicle_unparked_for_interlock(&self) -> bool {
        self.lifecycle.is_moving_or_unparked()
            || self.vehicle_app.tel.speed_kph_x10 > 0
            || matches!(
                self.vehicle_app.tel.gear,
                VehicleGear::Drive | VehicleGear::Low | VehicleGear::Reverse
            )
    }

    /// Returns the right-aligned disabled badge (`"Park Required"`, `"Low Battery"`, `"Backup Missing"`,
    /// `"Ignition Required"`, `"Busy"`, `"Auto Off"`) for gated `Settings -> System`, `Settings -> Vehicle`,
    /// and `Settings -> Display` rows when blocked (#55).
    pub fn setting_row_disabled_badge(&self, id: SettingRowId) -> Option<&'static str> {
        match id {
            SettingRowId::DisplayWakeForNav if self.is_auto_screen_off_disabled() => {
                Some("Auto Off")
            }
            SettingRowId::SystemBootOptions => self
                .effective_interlock_block(LifecycleOpKind::BootOptions)
                .map(InterlockBlockReason::row_badge),
            SettingRowId::SystemRebootStock => self
                .effective_interlock_block(LifecycleOpKind::RebootToStock)
                .map(InterlockBlockReason::row_badge),
            SettingRowId::SystemUsbKey => self
                .effective_interlock_block(LifecycleOpKind::UsbUpdate)
                .map(InterlockBlockReason::row_badge),
            SettingRowId::CameraMode => (self.reverse.hw_engaged
                || self.screen == Screen::Reverse
                || self.is_vehicle_unparked_for_interlock())
            .then_some("Park Required"),
            SettingRowId::VehicleSetting(key) => {
                if self.reverse.hw_engaged || self.screen == Screen::Reverse {
                    Some("Park Required")
                } else if self.vehicle_app.tel.ignition != IgnitionState::Run {
                    Some("Ignition Required")
                } else if key.requires_parked() && self.is_vehicle_unparked_for_interlock() {
                    Some("Park Required")
                } else if key == VehicleSettingKey::HudBrightness
                    && self.vehicle_state.hud_auto_brightness_state() == Some(true)
                {
                    Some("Auto")
                } else if key == VehicleSettingKey::HudCalibration
                    && self.vehicle_state.hud_auto_brightness_state() == Some(false)
                {
                    Some("Manual")
                } else {
                    None
                }
            }
            SettingRowId::VehicleHudBrightnessPercent => {
                if self.reverse.hw_engaged || self.screen == Screen::Reverse {
                    Some("Park Required")
                } else if self.vehicle_app.tel.ignition != IgnitionState::Run {
                    Some("Ignition Required")
                } else if self.vehicle_state.hud_auto_brightness_state() == Some(true) {
                    Some("Auto")
                } else {
                    None
                }
            }
            SettingRowId::DevHomeWifiSetup
            | SettingRowId::DevUploadLogsNow
            | SettingRowId::DevLiveSshDebug
            | SettingRowId::DevAuthorizeSsh => self.dev_row_disabled_badge(id),
            _ => None,
        }
    }

    /// Disabled badge (`"Park Required"` / `"Ignition Required"`) for Vehicle app maintenance and
    /// average-fuel writes (`CmdMaintenanceAction`, matching Layer-1 `mzdd-core` Parked + IG-ON 1:1).
    pub fn maintenance_action_disabled_badge(&self) -> Option<&'static str> {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            Some("Park Required")
        } else if self.vehicle_app.tel.ignition != IgnitionState::Run {
            Some("Ignition Required")
        } else if self.is_vehicle_unparked_for_interlock() {
            Some("Park Required")
        } else {
            None
        }
    }

    /// Canonical confirm-gated Maintenance reset specification `(action, title, detail)` by Concept C service.
    pub const fn vehicle_service_reset_spec(
        service: MaintenanceServiceId,
        oil_flexible: bool,
    ) -> (MaintenanceAction, &'static str, &'static str) {
        match service {
            MaintenanceServiceId::Oil if oil_flexible => (
                MaintenanceAction::reset_oil_deterioration(),
                "Reset Oil Life?",
                "Resets flexible engine oil life monitor to 100%.",
            ),
            MaintenanceServiceId::Oil => (
                MaintenanceAction::clear_oil_change(),
                "Reset Oil Change?",
                "Resets oil change reminder & clears cluster wrench.",
            ),
            MaintenanceServiceId::Tires => (
                MaintenanceAction::clear_tire_rotation(),
                "Reset Tire Rotation?",
                "Resets tire rotation reminder & clears cluster wrench.",
            ),
            MaintenanceServiceId::Scheduled => (
                MaintenanceAction::clear_scheduled_maint(),
                "Reset Scheduled Service?",
                "Resets scheduled maintenance reminder & clears cluster wrench.",
            ),
        }
    }

    /// Canonical confirm-gated Vehicle reset specification `(action, title, detail)` by tab & index.
    pub const fn vehicle_reset_spec(
        tab: VehicleTab,
        idx: usize,
    ) -> Option<(MaintenanceAction, &'static str, &'static str)> {
        match (tab, idx) {
            (VehicleTab::Economy, 0) => Some((
                MaintenanceAction::reset_avg_fuel(),
                "Reset Average Fuel?",
                "Clears cluster average fuel economy & trip baseline.",
            )),
            (VehicleTab::Maintenance, 0) => Some(Self::vehicle_service_reset_spec(
                MaintenanceServiceId::Oil,
                true,
            )),
            (VehicleTab::Maintenance, 1) => Some(Self::vehicle_service_reset_spec(
                MaintenanceServiceId::Oil,
                false,
            )),
            (VehicleTab::Maintenance, 2) => Some(Self::vehicle_service_reset_spec(
                MaintenanceServiceId::Scheduled,
                false,
            )),
            (VehicleTab::Maintenance, 3) => Some(Self::vehicle_service_reset_spec(
                MaintenanceServiceId::Tires,
                false,
            )),
            _ => None,
        }
    }

    /// Open a confirm-gated Economy Average Fuel reset overlay if parked & IG-ON, else show calm notice.
    pub(crate) fn request_vehicle_avg_fuel_reset(&mut self) {
        if let Some(badge) = self.maintenance_action_disabled_badge() {
            let msg = match badge {
                "Ignition Required" => "Switch Ignition to ON to reset",
                _ => "Shift to Park to reset",
            };
            self.set_status_notice_for(msg, 3.0);
            return;
        }
        if let Some((action, title, detail)) = Self::vehicle_reset_spec(VehicleTab::Economy, 0) {
            self.open_confirm(ConfirmKind::MaintenanceReset {
                action,
                service: None,
                title,
                detail,
            });
        }
    }

    /// Open a confirm-gated Concept C Maintenance service reset overlay if parked & IG-ON.
    pub(crate) fn request_maint_service_reset(&mut self, service: MaintenanceServiceId) {
        if let Some(badge) = self.maintenance_action_disabled_badge() {
            let msg = match badge {
                "Ignition Required" => "Switch Ignition to ON to reset",
                _ => "Shift to Park to reset",
            };
            self.set_status_notice_for(msg, 3.0);
            return;
        }
        let (action, title, detail) = Self::vehicle_service_reset_spec(
            service,
            self.vehicle_app.tel.maint_schedules.oil_flexible,
        );
        self.open_confirm(ConfirmKind::MaintenanceReset {
            action,
            service: Some(service),
            title,
            detail,
        });
    }

    /// Dismiss the sticky first-boot removable-USB notice explicitly (also auto-clears at 0 ms on USB unplug, #55).
    pub fn dismiss_first_boot_notice(&mut self) {
        if self.lifecycle.first_boot_usb_notice {
            self.lifecycle.first_boot_usb_notice = false;
            self.push_action(KodoAction::DismissFirstBootNotice);
            self.sync_frame_immediate();
        }
    }

    /// Update live-USB Try mode immediately from `StateSnapshot.flags` (`MzdFlags::LIVE_USB`, bit 21)
    /// so Settings -> System (`"Return to Mazda Connect"`) and USB popup suppression stay coherent
    /// even before the first `HalEvent::Lifecycle` frame arrives.
    pub fn set_live_usb_try(&mut self, live_usb_try: bool) {
        if self.lifecycle.live_usb_try == live_usb_try {
            return;
        }
        self.lifecycle.live_usb_try = live_usb_try;
        self.rebuild_system_settings_rows_preserving_focus();
        if live_usb_try {
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::UsbOsBundlePrompt { .. }));
        }
        self.sync_frame_immediate();
    }

    /// Update Zero-SD storage mode, optional SD card presence, first-boot removable-USB notice,
    /// vehicle safety interlocks, verified Ed25519 USB Key, and Step-3 lifecycle op state (#54, #55).
    pub fn set_system_lifecycle(&mut self, next: SystemLifecycleUiState) {
        let prev = self.lifecycle;
        let usb_now_present = next.usb_key.is_some();
        let usb_freshly_inserted = usb_now_present && !self.usb_prompts.last_key_present;
        if !usb_now_present {
            self.usb_prompts.key_prompt_dismissed = false;
        }
        self.usb_prompts.last_key_present = usb_now_present;
        self.lifecycle = next;
        if !matches!(self.lifecycle.op_state, LifecycleOpState::Idle) {
            self.cancel_boot_veil_immediate();
        }

        // Keep Settings -> System -> Storage row synced honestly with live storage mode.
        let storage_changed = self.system_storage_text.as_str() != next.storage_mode.label();
        self.system_storage_text
            .set_trunc(next.storage_mode.label());
        if prev.direct_ibc_installed != next.direct_ibc_installed
            || prev.live_usb_try != next.live_usb_try
            || prev.usb_key != next.usb_key
            || prev.storage_mode != next.storage_mode
            || storage_changed
        {
            self.rebuild_system_settings_rows_preserving_focus();
        }

        // Defense-in-depth: live-USB Try mode never keeps a USB OS bundle modal open.
        if next.live_usb_try {
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::UsbOsBundlePrompt { .. }));
        }

        // Auto-dismiss passive USB Key prompt / USB Update confirm at 0 ms on unplug or motion!
        if !usb_now_present {
            self.modals.dismiss_matching(|k| {
                matches!(
                    k,
                    ConfirmKind::UsbKeyPrompt { .. } | ConfirmKind::UsbUpdateConfirm { .. }
                )
            });
        }

        if next.is_moving_or_unparked() {
            self.handle_dev_motion_interlock();
        }
        if next.is_moving_or_unparked() || next.safety.block.is_some() {
            self.dismiss_interlocked_confirms(next);
        }

        // Step-3 pure-obsidian op screen takes priority over non-SSP confirm overlays (both active
        // and any lower-priority confirm stashed behind a Critical warning).
        if !matches!(next.op_state, LifecycleOpState::Idle) {
            self.deny_ssh_auth_if_open();
            self.modals.dismiss_on_lifecycle_op();
        } else {
            self.sync_critical_warning_modal();
        }

        if usb_freshly_inserted && self.maybe_auto_prompt_usb_key(next) {
            return;
        }

        self.maybe_present_usb_os_bundle_prompt();
        self.sync_frame_immediate();
    }

    fn dismiss_interlocked_confirms(&mut self, next: SystemLifecycleUiState) {
        if self.maintenance_action_disabled_badge().is_some() {
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::MaintenanceReset { .. }));
        }
        if self.effective_usb_bundle_interlock_block(false).is_some() {
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::UsbOsBundlePrompt { .. }));
        }
        let usb_update_block = self.effective_interlock_block(LifecycleOpKind::UsbUpdate);
        let reboot_stock_block = self.effective_interlock_block(LifecycleOpKind::RebootToStock);
        let moving_or_unparked = next.is_moving_or_unparked();
        self.modals.dismiss_matching(|k| {
            matches!(k, ConfirmKind::UsbKeyPrompt { kind: usb_kind, .. }
                if moving_or_unparked
                    || (usb_kind == UsbKeyKind::Update && usb_update_block.is_some()))
        });
        if matches!(
            self.modals.active(),
            Some(ConfirmKind::UsbUpdateConfirm { .. })
        ) && let Some(reason) = usb_update_block
        {
            self.modals.clear_active();
            if self.screen != Screen::Reverse {
                self.set_status_notice_for(reason.notice_text(LifecycleOpKind::UsbUpdate), 3.0);
            }
        } else if self.modals.active() == Some(ConfirmKind::RebootToStock)
            && let Some(reason) = reboot_stock_block
        {
            self.modals.clear_active();
            if self.screen != Screen::Reverse {
                self.set_status_notice_for(reason.notice_text(LifecycleOpKind::RebootToStock), 3.0);
            }
        }
        self.modals.dismiss_matching(|k| {
            (matches!(k, ConfirmKind::UsbUpdateConfirm { .. }) && usb_update_block.is_some())
                || (k == ConfirmKind::RebootToStock && reboot_stock_block.is_some())
        });
    }

    /// Calm zero-driving-hijack passive USB Key auto-prompt (ONLY when freshly inserted after boot,
    /// NOT during first-boot removable-USB notice, strictly parked, NOT in Reverse/CarPlay, on Home/Settings!).
    fn maybe_auto_prompt_usb_key(&mut self, next: SystemLifecycleUiState) -> bool {
        if self.usb_prompts.key_prompt_dismissed
            || next.first_boot_usb_notice
            || next.is_moving_or_unparked()
            || self.reverse.hw_engaged
            || !matches!(self.screen, Screen::Home | Screen::Settings)
            || !self.sleep.is_awake()
            || self.modals.is_open()
            || !matches!(next.op_state, LifecycleOpState::Idle)
        {
            return false;
        }
        let Some(usb) = next.usb_key else {
            return false;
        };
        if !usb.inserted_after_boot {
            return false;
        }
        let permitted = usb.kind == UsbKeyKind::Reinstall
            || self
                .effective_interlock_block(LifecycleOpKind::UsbUpdate)
                .is_none();
        if !permitted {
            return false;
        }
        self.open_confirm(ConfirmKind::UsbKeyPrompt {
            kind: usb.kind,
            version: usb.version,
        });
        true
    }

    pub(crate) fn is_lifecycle_op_blocking_input(&self) -> bool {
        !matches!(self.lifecycle.op_state, LifecycleOpState::Idle)
    }

    pub(crate) fn try_dismiss_lifecycle_failure(&mut self) -> bool {
        if matches!(self.lifecycle.op_state, LifecycleOpState::Failed { .. }) {
            self.lifecycle.op_state = LifecycleOpState::Idle;
            self.push_action(KodoAction::DismissLifecycleFailure);
            self.sync_critical_warning_modal();
            self.sync_frame_immediate();
            true
        } else {
            false
        }
    }
}
