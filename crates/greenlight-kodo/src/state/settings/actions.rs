//! Settings row activation, silent persistence hydration, and OEM/local row mutators.

use mzd_protocol::VehicleSettingValue;

use super::super::data::SettingRowId;
use super::super::{
    CameraModeUi, ConfirmKind, KodoAction, KodoEngine, KodoSettingValue, LifecycleOpKind, Screen,
    SettingKind, SettingRow, SettingsRowAction, SettingsZone,
};
use super::SettingsRowTarget;

impl KodoEngine {
    pub(crate) fn activate_settings_action(&mut self, action: SettingsRowAction) {
        match action {
            SettingsRowAction::OpenVehicleGroup(group) => {
                self.open_vehicle_settings_group(group);
            }
            SettingsRowAction::PairNewIphone => {
                // Unified full-screen Pairing Horizon (blooms in-place on the exact same Curved Horizon,
                // returning cleanly to Settings -> Phones on Stop/Back!)
                self.start_pairing_horizon(Screen::Settings, false);
            }
            SettingsRowAction::ConnectPairedDevice(idx) => {
                if self.is_device_carplay_connecting(idx) {
                    self.cancel_connecting_device();
                } else {
                    self.initiate_connect_device(idx, true);
                }
            }
            SettingsRowAction::UsbKey => {
                let Some(usb) = self.lifecycle.usb_key else {
                    return;
                };
                if let Some(reason) = self.effective_interlock_block(LifecycleOpKind::UsbUpdate) {
                    self.set_status_notice_for(reason.notice_text(LifecycleOpKind::UsbUpdate), 3.0);
                    return;
                }
                self.open_confirm(ConfirmKind::UsbUpdateConfirm {
                    kind: usb.kind,
                    version: usb.version,
                });
            }
            SettingsRowAction::BootOptions => {
                if let Some(reason) = self.effective_interlock_block(LifecycleOpKind::BootOptions) {
                    self.set_status_notice_for(
                        reason.notice_text(LifecycleOpKind::BootOptions),
                        3.0,
                    );
                    return;
                }
                // Hand off directly to standalone `mzd-boot`'s interactive menu (Stock Mazda
                // Connect, Restore Factory, USB boot — zero double-confirm inside Greenlight and
                // zero transient ~200-500 ms "Opening Boot Options…" flash before LVDS blanks).
                self.push_action(KodoAction::RequestEnterBootMenu);
            }
            SettingsRowAction::RebootToStock => {
                if let Some(reason) = self.effective_interlock_block(LifecycleOpKind::RebootToStock)
                {
                    self.set_status_notice_for(
                        reason.notice_text(LifecycleOpKind::RebootToStock),
                        3.0,
                    );
                    return;
                }
                self.open_confirm(ConfirmKind::RebootToStock);
            }
            SettingsRowAction::ClearPairings => {
                self.open_confirm(ConfirmKind::ClearPairings);
            }
            SettingsRowAction::OpenWifiAndUpdates => {
                self.open_wifi_and_updates();
            }
            SettingsRowAction::OpenPhonesSettings => {
                self.open_phones_from_wifi();
            }
            SettingsRowAction::OpenDeveloperOptions => {
                self.open_developer_options();
            }
            SettingsRowAction::OpenDevHomeWifiSetup => {
                self.open_dev_wifi_qr();
            }
            SettingsRowAction::DevUploadLogsNow => {
                self.trigger_dev_upload_now();
            }
            SettingsRowAction::ToggleDevLiveSshDebug => {
                self.toggle_dev_live_ssh_debug();
            }
            SettingsRowAction::OpenDevSshAuthWindow => {
                self.open_dev_ssh_auth_window();
            }
            SettingsRowAction::DevForgetHomeWifi => {
                self.open_confirm(ConfirmKind::ForgetHomeWifi);
            }
        }
    }

    pub(crate) fn is_auto_screen_off_disabled(&self) -> bool {
        matches!(
            self.find_setting_row(SettingRowId::DisplayAutoScreenOff),
            Some(SettingRow {
                kind: SettingKind::Cycle { idx: 0, .. },
                ..
            })
        )
    }

    pub(crate) fn commit_auto_screen_off_cycle(&mut self, pending_idx: usize) {
        let mut committed = false;
        if let Some(SettingRow {
            kind: SettingKind::Cycle { options, idx },
            ..
        }) = self.find_setting_row_mut(SettingRowId::DisplayAutoScreenOff)
            && pending_idx > 0
            && pending_idx < options.len()
            && *idx != pending_idx
        {
            *idx = pending_idx;
            committed = true;
        }
        if committed
            && let Some((canon_cat, canon_row)) = SettingRowId::DisplayAutoScreenOff.to_canonical()
        {
            self.push_action(KodoAction::SettingChanged {
                cat_idx: canon_cat,
                row_idx: canon_row,
                value: pending_idx as i32,
            });
        }
    }

    pub fn set_setting_cycle_silent(&mut self, cat_idx: usize, row_idx: usize, new_idx: usize) {
        let target_row = if let Some(id) = SettingRowId::from_canonical(cat_idx, row_idx) {
            self.find_setting_row_mut(id)
        } else {
            self.settings
                .get_mut(cat_idx)
                .and_then(|c| c.rows.get_mut(row_idx))
        };
        let mut updated_id: Option<SettingRowId> = None;
        if let Some(SettingRow {
            id,
            kind: SettingKind::Cycle { options, idx },
            ..
        }) = target_row
            && new_idx < options.len()
        {
            *idx = new_idx;
            updated_id = Some(*id);
        }
        if let Some(id) = updated_id {
            if id == SettingRowId::DisplayAutoScreenOff && new_idx > 0 {
                self.modals
                    .dismiss_matching(|k| matches!(k, ConfirmKind::AutoScreenOffInfo { .. }));
            }
            self.sync_frame_immediate();
        }
    }

    pub fn set_setting_toggle_silent(&mut self, cat_idx: usize, row_idx: usize, new_on: bool) {
        let target_row = if let Some(id) = SettingRowId::from_canonical(cat_idx, row_idx) {
            self.find_setting_row_mut(id)
        } else {
            self.settings
                .get_mut(cat_idx)
                .and_then(|c| c.rows.get_mut(row_idx))
        };
        if let Some(SettingRow {
            kind: SettingKind::Toggle { on },
            ..
        }) = target_row
        {
            *on = new_on;
            self.sync_frame_immediate();
        }
    }

    /// Silently synchronize a Slider setting row without emitting `KodoAction::SettingChanged`
    /// or `KodoAction::SetNightTrim` (used for boot hydration from `greenlight-persist`).
    pub fn set_setting_slider_silent(&mut self, cat_idx: usize, row_idx: usize, new_val: i32) {
        let target_row = if let Some(id) = SettingRowId::from_canonical(cat_idx, row_idx) {
            self.find_setting_row_mut(id)
        } else {
            self.settings
                .get_mut(cat_idx)
                .and_then(|c| c.rows.get_mut(row_idx))
        };
        if let Some(SettingRow {
            kind: SettingKind::Slider { val, min, max, .. },
            ..
        }) = target_row
        {
            *val = new_val.clamp(*min, *max);
            self.sync_frame_immediate();
        }
    }

    pub(crate) fn vehicle_setting_block_notice(
        row_id: SettingRowId,
        badge: &'static str,
    ) -> &'static str {
        if row_id == SettingRowId::CameraMode && badge == "Park Required" {
            return "Stop in Park or Neutral to change camera mode";
        }
        match badge {
            "Ignition Required" => "Switch Ignition to ON to change vehicle settings",
            "Park Required" => "Shift to Park to change vehicle settings",
            "Auto" => "Turn off HUD Auto Brightness to adjust manually",
            "Manual" => "Turn on HUD Auto Brightness to adjust calibration",
            "Auto Off" => "Enable Auto Screen-Off first",
            other => other,
        }
    }

    pub(crate) fn set_row_toggle_in(
        &mut self,
        target: SettingsRowTarget,
        row_idx: usize,
        new_on: bool,
    ) {
        if let Some(row) = self.rows_for_target(target).get(row_idx)
            && let Some(badge) = self.setting_row_disabled_badge(row.id)
        {
            self.set_status_notice_for(Self::vehicle_setting_block_notice(row.id, badge), 3.0);
            return;
        }
        let mut changed_id: Option<SettingRowId> = None;
        if let Some(SettingRow {
            id,
            kind: SettingKind::Toggle { on },
            ..
        }) = self.rows_for_target_mut(target).get_mut(row_idx)
            && *on != new_on
        {
            *on = new_on;
            changed_id = Some(*id);
        }
        if let Some(row_id) = changed_id {
            let fallback_cat = match target {
                SettingsRowTarget::Category(c) => c,
                SettingsRowTarget::VehicleGroup(_)
                | SettingsRowTarget::Wifi
                | SettingsRowTarget::Developer => self.set_cat_idx,
            };
            match row_id {
                SettingRowId::WifiAutoDownloadUpdates => {
                    self.dev.auto_download_updates = new_on;
                    self.push_action(KodoAction::SetAutoDownloadUpdates { enabled: new_on });
                }
                SettingRowId::WifiShareDiagnostics => {
                    self.dev.auto_upload = new_on;
                    self.push_action(KodoAction::SetDevAutoUploadLogs { enabled: new_on });
                }
                SettingRowId::AudioEq(param) => {
                    let v = i8::from(new_on);
                    self.vehicle_state.set_eq_value(param, v);
                    self.push_action(KodoAction::SetAudioEq { param, value: v });
                }
                SettingRowId::VehicleSetting(key) => {
                    let v = KodoSettingValue::Bool(new_on);
                    self.vehicle_state.set_bcm_value(key, &v.to_hal());
                    if self.set_zone == SettingsZone::Adjust
                        && self
                            .active_settings_rows()
                            .get(self.set_row_idx)
                            .is_some_and(|r| self.setting_row_disabled_badge(r.id).is_some())
                    {
                        self.set_zone = SettingsZone::Pane;
                    }
                    self.push_action(KodoAction::SetVehicleSetting { key, value: v });
                }
                _ => {
                    let (canon_cat, canon_row) =
                        row_id.to_canonical().unwrap_or((fallback_cat, row_idx));
                    self.push_action(KodoAction::SettingChanged {
                        cat_idx: canon_cat,
                        row_idx: canon_row,
                        value: i32::from(new_on),
                    });
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_setting_slider(&mut self, cat_idx: usize, row_idx: usize, new_val: i32) {
        self.set_row_slider_in(SettingsRowTarget::Category(cat_idx), row_idx, new_val);
    }

    pub(crate) fn set_row_slider_in(
        &mut self,
        target: SettingsRowTarget,
        row_idx: usize,
        new_val: i32,
    ) {
        if let Some(row) = self.rows_for_target(target).get(row_idx)
            && let Some(badge) = self.setting_row_disabled_badge(row.id)
        {
            self.set_status_notice_for(Self::vehicle_setting_block_notice(row.id, badge), 3.0);
            return;
        }
        let mut changed_id: Option<SettingRowId> = None;
        let mut clamped = new_val;
        if let Some(SettingRow {
            id,
            kind: SettingKind::Slider { val, min, max, .. },
            ..
        }) = self.rows_for_target_mut(target).get_mut(row_idx)
        {
            clamped = new_val.clamp(*min, *max);
            if *val != clamped {
                *val = clamped;
                changed_id = Some(*id);
            }
        }
        if let Some(row_id) = changed_id {
            let fallback_cat = match target {
                SettingsRowTarget::Category(c) => c,
                SettingsRowTarget::VehicleGroup(_)
                | SettingsRowTarget::Wifi
                | SettingsRowTarget::Developer => self.set_cat_idx,
            };
            match row_id {
                SettingRowId::AudioEq(param) => {
                    let v = param.clamp(clamped as i8);
                    self.vehicle_state.set_eq_value(param, v);
                    self.push_action(KodoAction::SetAudioEq { param, value: v });
                }
                SettingRowId::VehicleSetting(key) => {
                    let v = KodoSettingValue::Int(clamped);
                    self.vehicle_state.set_bcm_value(key, &v.to_hal());
                    self.push_action(KodoAction::SetVehicleSetting { key, value: v });
                }
                SettingRowId::VehicleHudBrightnessPercent => {
                    let pct = clamped.clamp(0, 100) as u8;
                    self.vehicle_state.hud_brightness_percent = pct;
                    self.push_action(KodoAction::SetHudBrightness { percent: pct });
                }
                _ => {
                    let (canon_cat, canon_row) =
                        row_id.to_canonical().unwrap_or((fallback_cat, row_idx));
                    self.push_action(KodoAction::SettingChanged {
                        cat_idx: canon_cat,
                        row_idx: canon_row,
                        value: clamped,
                    });
                    if row_id == SettingRowId::DisplayNightTrim {
                        self.push_action(KodoAction::SetNightTrim(clamped as i8));
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_setting_cycle(&mut self, cat_idx: usize, row_idx: usize, new_idx: usize) {
        self.set_row_cycle_in(SettingsRowTarget::Category(cat_idx), row_idx, new_idx);
    }

    pub(crate) fn set_row_cycle_in(
        &mut self,
        target: SettingsRowTarget,
        row_idx: usize,
        new_idx: usize,
    ) {
        if let Some(row) = self.rows_for_target(target).get(row_idx)
            && let Some(badge) = self.setting_row_disabled_badge(row.id)
        {
            self.set_status_notice_for(Self::vehicle_setting_block_notice(row.id, badge), 3.0);
            return;
        }
        if let Some(SettingRow {
            id: SettingRowId::DisplayAutoScreenOff,
            kind: SettingKind::Cycle { options, idx },
            ..
        }) = self.rows_for_target(target).get(row_idx)
            && *idx == 0
            && new_idx > 0
            && new_idx < options.len()
        {
            if self.set_zone == SettingsZone::Adjust {
                self.set_zone = SettingsZone::Pane;
            }
            self.open_confirm(ConfirmKind::AutoScreenOffInfo {
                pending_idx: new_idx,
            });
            return;
        }
        let prev_day = self.effective_day_mode();
        let mut changed_id: Option<SettingRowId> = None;
        if let Some(SettingRow {
            id,
            kind: SettingKind::Cycle { options, idx },
            ..
        }) = self.rows_for_target_mut(target).get_mut(row_idx)
            && new_idx < options.len()
            && *idx != new_idx
        {
            *idx = new_idx;
            changed_id = Some(*id);
        }
        if let Some(row_id) = changed_id {
            let fallback_cat = match target {
                SettingsRowTarget::Category(c) => c,
                SettingsRowTarget::VehicleGroup(_)
                | SettingsRowTarget::Wifi
                | SettingsRowTarget::Developer => self.set_cat_idx,
            };
            match row_id {
                SettingRowId::CameraMode => {
                    self.push_action(KodoAction::SetCameraMode(CameraModeUi::MODES[new_idx]));
                }
                SettingRowId::VehicleSetting(key) => {
                    if let Some(hal_val) = self.vehicle_state.cycle_index_to_value(key, new_idx) {
                        self.vehicle_state.set_bcm_value(key, &hal_val);
                        let v = match hal_val {
                            VehicleSettingValue::Bool(b) => KodoSettingValue::Bool(b),
                            VehicleSettingValue::Int(n) => KodoSettingValue::Int(n),
                        };
                        self.push_action(KodoAction::SetVehicleSetting { key, value: v });
                    }
                }
                _ => {
                    let (canon_cat, canon_row) =
                        row_id.to_canonical().unwrap_or((fallback_cat, row_idx));
                    self.push_action(KodoAction::SettingChanged {
                        cat_idx: canon_cat,
                        row_idx: canon_row,
                        value: new_idx as i32,
                    });
                    if row_id == SettingRowId::DisplayIllumination {
                        let new_day = self.effective_day_mode();
                        if new_day != prev_day {
                            self.push_action(KodoAction::SetDayMode(new_day));
                        }
                    }
                }
            }
        }
    }
}
