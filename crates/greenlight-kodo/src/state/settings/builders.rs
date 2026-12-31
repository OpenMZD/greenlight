//! Capability-gated Settings tab builders for Audio EQ, Vehicle sub-groups, CarPlay, and System.

use mzd_protocol::VehicleSettingKey;

use super::super::data::{
    AUDIO_EQ_UI_ORDER, AUDIO_ROW_NAV_DUCKING, AUDIO_ROW_STARTUP_VOL_CAP,
    CARPLAY_ROW_CLEAR_PAIRINGS, CARPLAY_ROW_COMMANDER_HOME, CARPLAY_ROW_PAIR_NEW, CAT_AUDIO,
    CAT_CARPLAY, CAT_DISPLAY, CAT_SYSTEM, KodoVehicleState, SETTINGS_CATS, SYSTEM_BCM_UI_ORDER,
    SYSTEM_ROW_BOOT_OPTIONS, SettingCategoryId, SettingRowId, StackStr, VehicleSettingsGroup,
    audio_eq_param_slot, settings_cat_x, vehicle_setting_key_slot,
};
use super::super::nav::NavRoute;
use super::super::{
    CameraModeUi, KodoEngine, MAX_PAIRED_DEVICES_UI, RowText, Screen, SettingCategory, SettingKind,
    SettingRow, SettingsRowAction, SettingsZone, UsbKeyKind,
};

fn format_group_count_hint(count: usize) -> RowText {
    use core::fmt::Write as _;
    let mut s = StackStr::<48>::new();
    let _ = write!(s, "{count}  ›");
    RowText::Dynamic(s)
}

impl KodoEngine {
    /// Rebuild the Display tail on camera discovery, reconnect or fallback.
    /// Keep focus on the same logical row if mode support changes mid-session.
    pub fn set_camera_mode(&mut self, mode: Option<CameraModeUi>) {
        let Some(idx) = self.category_index(SettingCategoryId::Display) else {
            return;
        };
        let on_display = !self.is_settings_subpage() && self.set_cat_idx == idx;
        let rows = &mut self.settings[idx].rows;
        let old_len = rows.len();
        let focused = rows.get(self.set_row_idx).map(|row| row.id);
        rows.truncate(SETTINGS_CATS[CAT_DISPLAY].rows.len());
        if let Some(mode) = mode {
            if let Some(next) = mode.next {
                rows.push(SettingRow {
                    id: SettingRowId::CameraMode,
                    label: RowText::Static("Camera Mode (Next Boot)"),
                    kind: SettingKind::Cycle {
                        options: &CameraModeUi::LABELS,
                        idx: CameraModeUi::index(next),
                    },
                });
            }
            rows.push(SettingRow {
                id: SettingRowId::CameraActive,
                label: RowText::Static("Active Camera Mode"),
                kind: SettingKind::Info {
                    val: RowText::Static(mode.current),
                },
            });
        }
        if on_display && old_len != rows.len() {
            if let Some(new_idx) = rows.iter().position(|row| Some(row.id) == focused) {
                self.set_row_idx = new_idx;
            } else {
                self.set_row_idx = self.set_row_idx.min(rows.len().saturating_sub(1));
                if self.set_zone == SettingsZone::Adjust {
                    self.set_zone = SettingsZone::Pane;
                }
            }
            if self.screen == Screen::Settings {
                self.drag = None;
            }
            self.sync_settings_scroll(true);
        }
        self.sync_frame_immediate();
    }

    /// Dynamically synchronize Kodo Settings with live-verified OEM vehicle hardware capabilities
    /// (`#31` Track 3, Kodo Rule 05):
    /// - Rebuilds `Audio` with verified `VBS_AM` EQ controls at top (preserving `Nav Ducking` & `Startup Vol Cap`).
    /// - Dynamically inserts/updates/removes the 5th `Vehicle` tab (`Audio · Vehicle · Display · CarPlay · System`)
    ///   strictly when >=1 verified ADD HUD or BCM control is active.
    /// - Shows the read-only `Amplifier` row in `System` strictly when `VBS_AM` EQ is verified.
    /// - Preserves focused category/row identity and cleanly exits `Adjust` if a focused row disappears.
    pub fn apply_vehicle_capabilities(&mut self, next: KodoVehicleState) {
        self.vehicle_state = next;

        // Snapshot active group, category & row identity before structural rebuild
        let prev_group = self.active_settings_group();
        let prev_cat_id = self.current_settings_cat_id();
        let prev_row_id = self
            .active_settings_rows()
            .get(self.set_row_idx)
            .map(|r| r.id);

        self.rebuild_audio_eq_rows(&next);
        self.rebuild_vehicle_groups_tab(&next);
        self.rebuild_system_settings_rows_inner();
        self.restore_settings_focus_after_rebuild(prev_group, prev_cat_id, prev_row_id);
        if self.set_zone == SettingsZone::Adjust
            && self
                .active_settings_rows()
                .get(self.set_row_idx)
                .is_some_and(|r| self.setting_row_disabled_badge(r.id).is_some())
        {
            self.set_zone = SettingsZone::Pane;
        }

        let snap_scroll = self.screen != Screen::Settings;
        self.sync_settings_scroll(snap_scroll);
        if snap_scroll {
            self.springs
                .cat_x
                .snap(settings_cat_x(self.set_cat_idx, self.settings.len()));
        }
        if let Some(norm) = self.focused_slider_norm() {
            if self.set_zone == SettingsZone::Adjust {
                self.springs.slider_norm.target = norm;
            } else {
                self.springs.slider_norm.snap(norm);
            }
        }
        self.sync_frame_immediate();
    }

    fn rebuild_audio_eq_rows(&mut self, next: &KodoVehicleState) {
        let nav_duck_row = self
            .find_setting_row(SettingRowId::AudioNavDucking)
            .copied()
            .unwrap_or(SETTINGS_CATS[CAT_AUDIO].rows[AUDIO_ROW_NAV_DUCKING]);
        let startup_cap_row = self
            .find_setting_row(SettingRowId::AudioStartupVolCap)
            .copied()
            .unwrap_or(SETTINGS_CATS[CAT_AUDIO].rows[AUDIO_ROW_STARTUP_VOL_CAP]);
        if let Some(audio_idx) = self.category_index(SettingCategoryId::Audio) {
            let rows = &mut self.settings[audio_idx].rows;
            rows.clear();
            for &param in &AUDIO_EQ_UI_ORDER {
                if next.eq_verified[audio_eq_param_slot(param)] {
                    rows.push(next.build_audio_eq_row(param));
                }
            }
            rows.push(nav_duck_row);
            rows.push(startup_cap_row);
        }
    }

    fn rebuild_vehicle_groups_tab(&mut self, next: &KodoVehicleState) {
        let bcm_has_hud_brightness = vehicle_setting_key_slot(VehicleSettingKey::HudBrightness)
            .is_some_and(|s| next.bcm_verified[s]);
        let mut non_empty_groups = 0usize;
        let mut sole_group: Option<VehicleSettingsGroup> = None;

        for group in VehicleSettingsGroup::ALL {
            let g_rows = &mut self.vehicle_group_rows[group.index()];
            g_rows.clear();
            let mut inserted_hud_pct = false;
            for &key in group.keys() {
                if group == VehicleSettingsGroup::ActiveDrivingDisplay
                    && key == VehicleSettingKey::HudBrightness
                    && !bcm_has_hud_brightness
                    && next.hud_verified
                {
                    g_rows.push(next.build_hud_brightness_percent_row());
                    inserted_hud_pct = true;
                }
                if vehicle_setting_key_slot(key).is_some_and(|s| next.bcm_verified[s]) {
                    g_rows.push(next.build_vehicle_setting_row(key));
                }
            }
            if group == VehicleSettingsGroup::ActiveDrivingDisplay
                && next.hud_verified
                && !bcm_has_hud_brightness
                && !inserted_hud_pct
            {
                g_rows.push(next.build_hud_brightness_percent_row());
            }
            if !g_rows.is_empty() {
                non_empty_groups += 1;
                sole_group = Some(group);
            }
        }

        self.vehicle_group_mode = non_empty_groups >= 2;
        let existing_vehicle_idx = self.category_index(SettingCategoryId::Vehicle);
        if non_empty_groups > 0 {
            let mut vehicle_rows = core::mem::take(&mut self.vehicle_rows_scratch);
            vehicle_rows.clear();
            if self.vehicle_group_mode {
                for group in VehicleSettingsGroup::ALL {
                    let count = self.vehicle_group_rows[group.index()].len();
                    if count > 0 {
                        vehicle_rows.push(SettingRow {
                            id: SettingRowId::VehicleGroup(group),
                            label: RowText::Static(group.title()),
                            kind: SettingKind::Action {
                                hint: format_group_count_hint(count),
                                action: SettingsRowAction::OpenVehicleGroup(group),
                            },
                        });
                    }
                }
            } else if let Some(only_g) = sole_group {
                // Smart single-group bypass: move rows directly into Vehicle root and keep
                // `vehicle_group_rows` empty so zero duplicate rows exist in `find_setting_row`.
                vehicle_rows.extend_from_slice(&self.vehicle_group_rows[only_g.index()]);
                self.vehicle_group_rows[only_g.index()].clear();
            }
            self.apply_vehicle_category_rows(existing_vehicle_idx, vehicle_rows);
        } else if let Some(v_idx) = existing_vehicle_idx {
            let removed = self.settings.remove(v_idx);
            self.vehicle_rows_scratch = removed.rows;
            self.vehicle_rows_scratch.clear();
        }
    }

    fn apply_vehicle_category_rows(
        &mut self,
        existing_vehicle_idx: Option<usize>,
        vehicle_rows: Vec<SettingRow>,
    ) {
        if let Some(v_idx) = existing_vehicle_idx {
            self.settings[v_idx].rows.clear();
            self.settings[v_idx].rows.extend_from_slice(&vehicle_rows);
            self.vehicle_rows_scratch = vehicle_rows;
        } else {
            let mut rows = Vec::with_capacity(32);
            rows.extend_from_slice(&vehicle_rows);
            self.vehicle_rows_scratch = vehicle_rows;
            let insert_at = self
                .category_index(SettingCategoryId::Audio)
                .map(|i| i + 1)
                .unwrap_or(0)
                .min(self.settings.len());
            self.settings.insert(
                insert_at,
                SettingCategory {
                    id: SettingCategoryId::Vehicle,
                    name: SettingCategoryId::Vehicle.title(),
                    rows,
                },
            );
        }
    }

    fn restore_settings_focus_after_rebuild(
        &mut self,
        prev_group: Option<VehicleSettingsGroup>,
        prev_cat_id: SettingCategoryId,
        prev_row_id: Option<SettingRowId>,
    ) {
        if let Some(open_group) = prev_group {
            self.restore_open_vehicle_group_focus(open_group, prev_row_id);
        } else if matches!(
            self.nav_stack.top(),
            NavRoute::SettingsWifi
                | NavRoute::SettingsCarPlayWifi
                | NavRoute::SettingsDeveloper
                | NavRoute::SettingsDevWifiQr
        ) {
            self.set_cat_idx = self.category_index(prev_cat_id).unwrap_or(0);
            let row_count = self.active_settings_rows().len();
            self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
        } else {
            self.restore_top_category_focus(prev_cat_id, prev_row_id);
        }
    }

    fn restore_open_vehicle_group_focus(
        &mut self,
        open_group: VehicleSettingsGroup,
        prev_row_id: Option<SettingRowId>,
    ) {
        if self.vehicle_group_mode
            && !self.vehicle_group_rows[open_group.index()].is_empty()
            && let Some(v_idx) = self.category_index(SettingCategoryId::Vehicle)
        {
            self.set_cat_idx = v_idx;
            let g_rows = &self.vehicle_group_rows[open_group.index()];
            if let Some(target_row_id) = prev_row_id
                && let Some(new_row_idx) = g_rows.iter().position(|r| r.id == target_row_id)
            {
                self.set_row_idx = new_row_idx;
            } else {
                self.set_row_idx = self.set_row_idx.min(g_rows.len().saturating_sub(1));
                if self.set_zone == SettingsZone::Adjust {
                    self.set_zone = SettingsZone::Pane;
                }
            }
        } else if let Some(v_idx) = self.category_index(SettingCategoryId::Vehicle) {
            // Open group became empty OR Vehicle collapsed to single-group bypass:
            // cleanly pop NavStack back to Settings(Vehicle) and exit Adjust!
            if matches!(self.nav_stack.top(), NavRoute::SettingsGroup(_)) {
                let _ = self.nav_stack.pop();
            }
            if self.nav_stack.top() != NavRoute::Settings(SettingCategoryId::Vehicle) {
                self.nav_stack
                    .reset_to(NavRoute::Settings(SettingCategoryId::Vehicle));
            }
            self.set_cat_idx = v_idx;
            self.set_zone = SettingsZone::Pane;
            let row_count = self.settings[v_idx].rows.len();
            if let Some(target_row_id) = prev_row_id
                && let Some(new_row_idx) = self.settings[v_idx]
                    .rows
                    .iter()
                    .position(|r| r.id == target_row_id)
            {
                self.set_row_idx = new_row_idx;
            } else {
                self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
            }
            self.set_scroll_idx = 0;
            self.settle_settings_sub_transition();
        } else {
            // Vehicle tab disappeared completely
            self.set_cat_idx = 0;
            self.set_row_idx = 0;
            self.set_scroll_idx = 0;
            self.set_zone = SettingsZone::Rail;
            self.nav_stack
                .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
            self.settle_settings_sub_transition();
        }
    }

    fn restore_top_category_focus(
        &mut self,
        prev_cat_id: SettingCategoryId,
        prev_row_id: Option<SettingRowId>,
    ) {
        if let Some(new_cat_idx) = self.category_index(prev_cat_id) {
            self.set_cat_idx = new_cat_idx;
            let row_count = self.settings[new_cat_idx].rows.len();
            if let Some(target_row_id) = prev_row_id {
                if let Some(new_row_idx) = self.settings[new_cat_idx]
                    .rows
                    .iter()
                    .position(|r| r.id == target_row_id)
                {
                    self.set_row_idx = new_row_idx;
                } else {
                    self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
                    if self.set_zone == SettingsZone::Adjust {
                        self.set_zone = SettingsZone::Pane;
                    }
                }
            } else {
                self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
            }
        } else {
            self.set_cat_idx = 0;
            self.set_row_idx = 0;
            self.set_scroll_idx = 0;
            self.set_zone = SettingsZone::Rail;
            if matches!(
                self.nav_stack.top(),
                NavRoute::Settings(SettingCategoryId::Vehicle) | NavRoute::SettingsGroup(_)
            ) {
                self.nav_stack
                    .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
            }
        }
    }

    pub(crate) fn rebuild_carplay_settings_rows(&mut self) {
        let mut cp_statuses = [(false, false); MAX_PAIRED_DEVICES_UI];
        for (i, slot) in cp_statuses
            .iter_mut()
            .enumerate()
            .take(self.paired_devices.len())
        {
            *slot = (
                self.is_device_carplay_connected(i),
                self.is_device_carplay_connecting(i),
            );
        }

        let Some(cp_cat_idx) = self.category_index(SettingCategoryId::CarPlay) else {
            return;
        };
        let cat = &mut self.settings[cp_cat_idx];
        // Preserve current Commander Home cycle preference across paired phone updates.
        let cmd_home_row = cat
            .rows
            .iter()
            .find(|r| r.id == SettingRowId::CarPlayCommanderHome)
            .copied()
            .unwrap_or(SETTINGS_CATS[CAT_CARPLAY].rows[CARPLAY_ROW_COMMANDER_HOME]);
        let pair_new_row = SETTINGS_CATS[CAT_CARPLAY].rows[CARPLAY_ROW_PAIR_NEW];
        let clear_pairings_row = SETTINGS_CATS[CAT_CARPLAY].rows[CARPLAY_ROW_CLEAR_PAIRINGS];

        cat.rows.clear();
        cat.rows.push(pair_new_row);

        for (i, dev) in self.paired_devices.iter().enumerate() {
            let (is_cp_conn, is_cp_connecting) = cp_statuses[i];
            let hint = if is_cp_conn {
                RowText::Static("Connected  ›")
            } else if is_cp_connecting {
                RowText::Static("Connecting…")
            } else {
                RowText::Static("CarPlay  ›")
            };
            cat.rows.push(SettingRow {
                id: SettingRowId::CarPlayPairedDevice(i),
                label: RowText::Dynamic(StackStr::from_str_trunc(dev.name.as_str())),
                kind: SettingKind::Action {
                    hint,
                    action: SettingsRowAction::ConnectPairedDevice(i),
                },
            });
        }

        cat.rows.push(cmd_home_row);
        cat.rows.push(SettingRow {
            id: SettingRowId::CarPlayStatus,
            label: RowText::Static("Status"),
            kind: SettingKind::Info {
                val: RowText::Dynamic(self.carplay_status_text),
            },
        });
        cat.rows.push(clear_pairings_row);

        let max_idx = cat.rows.len().saturating_sub(1);
        let viewing_carplay = self.nav_stack.top() == NavRoute::SettingsCarPlayWifi
            || (!self.is_settings_subpage() && self.set_cat_idx == cp_cat_idx);
        if viewing_carplay {
            if self.set_row_idx > max_idx {
                self.set_row_idx = max_idx;
            }
            self.sync_settings_scroll(false);
        }
    }

    /// Rebuild `Settings -> System` in exact capability-gated order (#31, #55) with zero heap alloc:
    /// 1. [if verified Ed25519 USB Key] Update Greenlight (`vX.Y · USB ›`) / Reinstall from USB (`›`)
    /// 2. [if VBS_AM verified] Amplifier (Info)
    /// 3. Storage (Info)
    /// 4. Greenlight (Info)
    /// 5. MCU / VIP Link (Info)
    /// 6. Boot Options… (`›`, installed mode -> `mzd-boot` menu) OR Return to Mazda Connect (`›`, Live-USB Try)
    pub(crate) fn rebuild_system_settings_rows_inner(&mut self) {
        let boot_row = if self.lifecycle.live_usb_try {
            SettingRow {
                id: SettingRowId::SystemRebootStock,
                label: RowText::Static("Return to Mazda Connect"),
                kind: SettingKind::Action {
                    hint: RowText::Static("›"),
                    action: SettingsRowAction::RebootToStock,
                },
            }
        } else {
            SETTINGS_CATS[CAT_SYSTEM].rows[SYSTEM_ROW_BOOT_OPTIONS]
        };
        let Some(sys_idx) = self.category_index(SettingCategoryId::System) else {
            return;
        };
        let rows = &mut self.settings[sys_idx].rows;
        rows.clear();

        // OEM regional/cluster unit items placed cleanly at top of System (capability-gated).
        for &key in &SYSTEM_BCM_UI_ORDER {
            if vehicle_setting_key_slot(key).is_some_and(|s| self.vehicle_state.bcm_verified[s]) {
                rows.push(self.vehicle_state.build_vehicle_setting_row(key));
            }
        }

        if let Some(usb) = self.lifecycle.usb_key {
            let (label, hint) = match usb.kind {
                UsbKeyKind::Update => {
                    let mut h = StackStr::<48>::new();
                    if usb.version.is_empty() {
                        h.set_trunc("USB  ›");
                    } else {
                        use core::fmt::Write as _;
                        let _ = write!(h, "{} · USB  ›", usb.version.as_str());
                    }
                    (RowText::Static("Update Greenlight"), RowText::Dynamic(h))
                }
                UsbKeyKind::Reinstall => {
                    (RowText::Static("Reinstall from USB"), RowText::Static("›"))
                }
            };
            rows.push(SettingRow {
                id: SettingRowId::SystemUsbKey,
                label,
                kind: SettingKind::Action {
                    hint,
                    action: SettingsRowAction::UsbKey,
                },
            });
        }

        // User-facing Wi-Fi & Updates sub-page (always visible to all owners).
        rows.push(SettingRow {
            id: SettingRowId::SystemWifiAndUpdates,
            label: RowText::Static("Wi-Fi & Updates"),
            kind: SettingKind::Action {
                hint: RowText::Static("›"),
                action: SettingsRowAction::OpenWifiAndUpdates,
            },
        });

        if self.vehicle_state.has_any_eq() {
            rows.push(SettingRow {
                id: SettingRowId::SystemAmplifier,
                label: RowText::Static("Amplifier"),
                kind: SettingKind::Info {
                    val: RowText::Static(if self.vehicle_state.bose_amp_present {
                        "Bose External"
                    } else {
                        "Standard"
                    }),
                },
            });
        }

        rows.push(SettingRow {
            id: SettingRowId::SystemStorage,
            label: RowText::Static("Storage"),
            kind: SettingKind::Info {
                val: RowText::Dynamic(self.system_storage_text),
            },
        });
        rows.push(SettingRow {
            id: SettingRowId::SystemOsVersion,
            label: RowText::Static("Greenlight"),
            kind: SettingKind::Info {
                val: RowText::Dynamic(self.system_os_text),
            },
        });
        rows.push(SettingRow {
            id: SettingRowId::SystemVipLink,
            label: RowText::Static("MCU / VIP Link"),
            kind: SettingKind::Info {
                val: RowText::Dynamic(self.system_vip_text),
            },
        });
        if self.dev.enabled {
            rows.push(SettingRow {
                id: SettingRowId::SystemDeveloperOptions,
                label: RowText::Static("Developer Options"),
                kind: SettingKind::Action {
                    hint: RowText::Static("›"),
                    action: SettingsRowAction::OpenDeveloperOptions,
                },
            });
        }
        rows.push(boot_row);
    }

    pub(crate) fn rebuild_system_settings_rows_preserving_focus(&mut self) {
        let Some(sys_idx) = self.category_index(SettingCategoryId::System) else {
            return;
        };
        let on_sys = !self.is_settings_subpage() && self.set_cat_idx == sys_idx;
        let prev_row_id = if on_sys {
            self.settings[sys_idx]
                .rows
                .get(self.set_row_idx)
                .map(|r| r.id)
        } else {
            None
        };
        self.rebuild_system_settings_rows_inner();
        if on_sys {
            let row_count = self.settings[sys_idx].rows.len();
            if let Some(target_id) = prev_row_id {
                if let Some(new_idx) = self.settings[sys_idx]
                    .rows
                    .iter()
                    .position(|r| r.id == target_id)
                {
                    self.set_row_idx = new_idx;
                } else {
                    self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
                }
            } else {
                self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
            }
            self.sync_settings_scroll(self.screen != Screen::Settings);
        }
    }
}
