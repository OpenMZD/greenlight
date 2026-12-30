//! Settings layout lookups, OEM group navigation, scroll physics, and theme/policy queries.

mod actions;
mod builders;
mod developer;
mod motion;
#[cfg(test)]
pub(crate) use developer::extract_host_port;
pub use motion::{
    SETTINGS_SUB_TRANSITION_SECS, SettingsSubTransition, settings_sub_pane_alpha_mul,
};

use super::data::{
    CARPLAY_STANDBY_PALETTE, HOME_ITEMS, KodoVehicleState, SettingCategoryId, SettingRowId,
    TonePalette, USB_AUDIO_PALETTE, VehicleSettingsGroup, tone_palette,
};
use super::nav::NavRoute;
use super::{
    AudioSource, CarPlayLinkStatus, HOME_STOP_FM, HOME_STOP_MAPS, HOME_STOP_SETTINGS,
    HOME_STOP_VEHICLE, KodoEngine, STANDBY_RECONNECT_HINT_SECS, Screen, SettingKind, SettingRow,
    SettingsZone, StandbyMode,
};
use crate::layout::{
    SETTINGS_LIST_DEVELOPER, SETTINGS_LIST_GROUP_SUBPAGE, SETTINGS_LIST_STANDARD,
    SETTINGS_LIST_VEHICLE_GROUPS, SettingsListLayout,
};

/// Internal target selector for mutating a Settings row either on a top-level category tab,
/// inside an open OEM `VehicleSettingsGroup` sub-page, inside `Settings -> System -> Wi-Fi & Updates`,
/// or inside `Settings -> System -> Developer Options`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsRowTarget {
    Category(usize),
    VehicleGroup(VehicleSettingsGroup),
    Wifi,
    Developer,
}

/// Computes the visual screen Y coordinate for `row_idx` inside the active Settings pane,
/// accounting for smooth inline phone row expansion (`+8 * expand_e` above, `+66 * expand_e` below)
/// and the active [`SettingsListLayout`] (standard tab, grouped Vehicle root, or group sub-page).
/// Shared identically by `renderer/settings/`, `state/settings/`, and `state/touch/`.
pub fn settings_row_screen_y_with_layout(
    rows: &[SettingRow],
    row_idx: usize,
    expanded_phone_idx: Option<usize>,
    expand_e: f32,
    scroll_y: f32,
    layout: SettingsListLayout,
) -> f32 {
    let mut cur_y = layout.row_top;
    for (i, r) in rows.iter().enumerate() {
        let is_exp = expanded_phone_idx.is_some()
            && matches!(r.id, SettingRowId::CarPlayPairedDevice(di) if Some(di) == expanded_phone_idx);
        if is_exp {
            cur_y += expand_e * 8.0;
        }
        if i == row_idx {
            return cur_y - scroll_y;
        }
        cur_y += layout.row_pitch
            + if is_exp {
                expand_e * crate::layout::PHONE_INLINE_EXPAND_EXTRA_H
            } else {
                0.0
            };
    }
    layout.row_top + (row_idx as f32) * layout.row_pitch - scroll_y
}

/// Computes the visual screen Y coordinate for `row_idx` using [`SETTINGS_LIST_STANDARD`].
pub fn settings_row_screen_y(
    rows: &[SettingRow],
    row_idx: usize,
    expanded_phone_idx: Option<usize>,
    expand_e: f32,
    scroll_y: f32,
) -> f32 {
    settings_row_screen_y_with_layout(
        rows,
        row_idx,
        expanded_phone_idx,
        expand_e,
        scroll_y,
        SETTINGS_LIST_STANDARD,
    )
}

impl KodoEngine {
    /// Look up the current live index of a Settings category (`Audio`, `Vehicle`, `Display`,
    /// `CarPlay`, `System`), invariant across 4-tab and 5-tab capability layouts.
    pub fn category_index(&self, id: SettingCategoryId) -> Option<usize> {
        self.settings.iter().position(|c| c.id == id)
    }

    /// Semantic [`SettingCategoryId`] of the currently selected Settings tab.
    #[inline]
    pub(crate) fn current_settings_cat_id(&self) -> SettingCategoryId {
        self.settings
            .get(self.set_cat_idx)
            .map(|c| c.id)
            .unwrap_or(SettingCategoryId::Audio)
    }

    /// Active OEM `VehicleSettingsGroup` when `NavStack` top is `NavRoute::SettingsGroup(g)`.
    #[inline]
    pub fn active_settings_group(&self) -> Option<VehicleSettingsGroup> {
        match self.nav_stack.top() {
            NavRoute::SettingsGroup(raw) => VehicleSettingsGroup::from_u8(raw),
            _ => None,
        }
    }

    /// True when `Settings -> Vehicle` shows the grouped OEM sub-group list (`>= 2` non-empty
    /// groups) rather than single-group flat bypass (`<= 1` non-empty group).
    #[inline]
    pub fn is_vehicle_group_mode(&self) -> bool {
        self.vehicle_group_mode
    }

    /// Read-only slice of rows belonging to OEM `VehicleSettingsGroup` `group` (populated when
    /// `is_vehicle_group_mode()` is true; empty in single-group bypass mode).
    #[inline]
    pub fn vehicle_group_rows(&self, group: VehicleSettingsGroup) -> &[SettingRow] {
        &self.vehicle_group_rows[group.index()]
    }

    /// True when `NavStack` top is any drilled-in Settings sub-page (`SettingsGroup`,
    /// `SettingsWifi`, `SettingsCarPlayWifi`, `SettingsDeveloper`, or `SettingsDevWifiQr`)
    /// where the top category ridge recedes and `< Title` owns the top bar.
    #[inline]
    pub fn is_settings_subpage(&self) -> bool {
        matches!(
            self.nav_stack.top(),
            NavRoute::SettingsGroup(_)
                | NavRoute::SettingsWifi
                | NavRoute::SettingsCarPlayWifi
                | NavRoute::SettingsDeveloper
                | NavRoute::SettingsDevWifiQr
        )
    }

    /// Currently visible Settings row slice: the drilled-in `VehicleSettingsGroup`'s rows when
    /// inside `NavRoute::SettingsGroup(g)`, Wi-Fi & Updates rows when inside
    /// `NavRoute::SettingsWifi`, CarPlay Phones rows when inside `NavRoute::SettingsCarPlayWifi`,
    /// Developer Options rows when inside `NavRoute::SettingsDeveloper`, otherwise the selected
    /// top-level category's rows.
    #[inline]
    pub fn active_settings_rows(&self) -> &[SettingRow] {
        match self.nav_stack.top() {
            NavRoute::SettingsGroup(raw) => VehicleSettingsGroup::from_u8(raw)
                .map(|g| self.vehicle_group_rows[g.index()].as_slice())
                .unwrap_or(&[]),
            NavRoute::SettingsWifi => &self.wifi_rows,
            NavRoute::SettingsCarPlayWifi => self
                .category_index(SettingCategoryId::CarPlay)
                .and_then(|idx| self.settings.get(idx))
                .map(|c| c.rows.as_slice())
                .unwrap_or(&[]),
            NavRoute::SettingsDeveloper => &self.dev_rows,
            NavRoute::SettingsDevWifiQr => &[],
            _ => self
                .settings
                .get(self.set_cat_idx)
                .map(|c| c.rows.as_slice())
                .unwrap_or(&[]),
        }
    }

    #[inline]
    pub(crate) fn active_settings_target(&self) -> SettingsRowTarget {
        match self.nav_stack.top() {
            NavRoute::SettingsGroup(raw) => VehicleSettingsGroup::from_u8(raw)
                .map(SettingsRowTarget::VehicleGroup)
                .unwrap_or(SettingsRowTarget::Category(self.set_cat_idx)),
            NavRoute::SettingsWifi => SettingsRowTarget::Wifi,
            NavRoute::SettingsCarPlayWifi => SettingsRowTarget::Category(
                self.category_index(SettingCategoryId::CarPlay)
                    .unwrap_or(self.set_cat_idx),
            ),
            NavRoute::SettingsDeveloper => SettingsRowTarget::Developer,
            _ => SettingsRowTarget::Category(self.set_cat_idx),
        }
    }

    #[inline]
    pub(super) fn rows_for_target(&self, target: SettingsRowTarget) -> &[SettingRow] {
        match target {
            SettingsRowTarget::Category(cat_idx) => self
                .settings
                .get(cat_idx)
                .map(|c| c.rows.as_slice())
                .unwrap_or(&[]),
            SettingsRowTarget::VehicleGroup(group) => &self.vehicle_group_rows[group.index()],
            SettingsRowTarget::Wifi => &self.wifi_rows,
            SettingsRowTarget::Developer => &self.dev_rows,
        }
    }

    #[inline]
    pub(super) fn rows_for_target_mut(&mut self, target: SettingsRowTarget) -> &mut [SettingRow] {
        match target {
            SettingsRowTarget::Category(cat_idx) => self
                .settings
                .get_mut(cat_idx)
                .map(|c| c.rows.as_mut_slice())
                .unwrap_or(&mut []),
            SettingsRowTarget::VehicleGroup(group) => &mut self.vehicle_group_rows[group.index()],
            SettingsRowTarget::Wifi => &mut self.wifi_rows,
            SettingsRowTarget::Developer => &mut self.dev_rows,
        }
    }

    /// Active vertical layout metrics for the currently displayed Settings list.
    #[inline]
    pub fn settings_list_layout(&self) -> SettingsListLayout {
        if matches!(
            self.nav_stack.top(),
            NavRoute::SettingsWifi | NavRoute::SettingsDeveloper
        ) {
            SETTINGS_LIST_DEVELOPER
        } else if self.is_settings_subpage() {
            SETTINGS_LIST_GROUP_SUBPAGE
        } else if self.vehicle_group_mode
            && self.current_settings_cat_id() == SettingCategoryId::Vehicle
        {
            SETTINGS_LIST_VEHICLE_GROUPS
        } else {
            SETTINGS_LIST_STANDARD
        }
    }

    /// Push `NavRoute::SettingsGroup(group.as_u8())` onto `NavStack` and focus row 0 of `group`.
    pub(crate) fn open_vehicle_settings_group(&mut self, group: VehicleSettingsGroup) {
        if !self.vehicle_group_mode || self.vehicle_group_rows[group.index()].is_empty() {
            return;
        }
        let Some(v_idx) = self.category_index(SettingCategoryId::Vehicle) else {
            return;
        };
        self.collapse_expanded_phone(true);
        self.set_cat_idx = v_idx;
        self.set_zone = SettingsZone::Pane;
        self.set_row_idx = 0;
        self.set_scroll_idx = 0;
        self.nav_stack.reset_two_under_home(
            NavRoute::Settings(SettingCategoryId::Vehicle),
            NavRoute::SettingsGroup(group.as_u8()),
        );
        self.sync_settings_scroll(true);
        if let Some(norm) = self.focused_slider_norm() {
            self.springs.slider_norm.snap(norm);
        }
        self.begin_settings_sub_transition(1, false, None);
    }

    /// Pop `NavRoute::SettingsGroup(g)` back to `NavRoute::Settings(SettingCategoryId::Vehicle)`
    /// while restoring focus onto the exited group's row in `Vehicle` root.
    pub(crate) fn close_vehicle_settings_group(&mut self) {
        let popped_route = self.nav_stack.top();
        let popped_group = self.active_settings_group();
        if matches!(popped_route, NavRoute::SettingsGroup(_)) {
            let _ = self.nav_stack.pop();
        }
        if !matches!(self.nav_stack.top(), NavRoute::Settings(_)) {
            self.nav_stack
                .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
        }
        self.set_zone = SettingsZone::Pane;
        if let Some(v_idx) = self.category_index(SettingCategoryId::Vehicle) {
            self.set_cat_idx = v_idx;
            if let Some(group) = popped_group
                && let Some(row_i) = self.settings[v_idx]
                    .rows
                    .iter()
                    .position(|r| r.id == SettingRowId::VehicleGroup(group))
            {
                self.set_row_idx = row_i;
            } else {
                self.set_row_idx = 0;
            }
        } else {
            self.set_row_idx = 0;
        }
        self.set_scroll_idx = 0;
        self.sync_settings_scroll(true);
        let exit_title = matches!(popped_route, NavRoute::SettingsGroup(_)).then_some(popped_route);
        self.begin_settings_sub_transition(-1, false, exit_title);
    }

    /// Look up any Settings row by its stable [`SettingRowId`] across top-level tabs,
    /// grouped `Settings -> Vehicle` sub-pages, `Settings -> System -> Wi-Fi & Updates`,
    /// and `Settings -> System -> Developer Options`.
    pub fn find_setting_row(&self, id: SettingRowId) -> Option<&SettingRow> {
        self.settings
            .iter()
            .flat_map(|c| c.rows.iter())
            .chain(self.vehicle_group_rows.iter().flat_map(|g| g.iter()))
            .chain(self.wifi_rows.iter())
            .chain(self.dev_rows.iter())
            .find(|r| r.id == id)
    }

    pub(crate) fn find_setting_row_mut(&mut self, id: SettingRowId) -> Option<&mut SettingRow> {
        self.settings
            .iter_mut()
            .flat_map(|c| c.rows.iter_mut())
            .chain(
                self.vehicle_group_rows
                    .iter_mut()
                    .flat_map(|g| g.iter_mut()),
            )
            .chain(self.wifi_rows.iter_mut())
            .chain(self.dev_rows.iter_mut())
            .find(|r| r.id == id)
    }

    /// Read-only view of the currently applied capability-gated OEM vehicle state (`#31`).
    pub fn vehicle_state(&self) -> &KodoVehicleState {
        &self.vehicle_state
    }

    /// 1-Row Lookahead Settings scroll window (keeping any inline-expanded phone action bar visible).
    pub(crate) fn sync_settings_scroll(&mut self, snap: bool) {
        self.set_scroll_inertia_vy = 0.0;
        let layout = self.settings_list_layout();
        let row_len = self.active_settings_rows().len();
        let max_top = row_len.saturating_sub(layout.visible_rows);
        let mut top = self.set_scroll_idx.min(max_top);

        if self.set_row_idx >= top + layout.visible_rows - 1 {
            top = self
                .set_row_idx
                .saturating_sub(layout.visible_rows - 2)
                .min(max_top);
        } else if self.set_row_idx <= top && top > 0 {
            top = self.set_row_idx.saturating_sub(1);
        }

        self.set_scroll_idx = top;
        let mut target_y = (top as f32) * layout.row_pitch;
        let allows_phone_expand =
            !self.is_settings_subpage() || self.nav_stack.top() == NavRoute::SettingsCarPlayWifi;
        if allows_phone_expand && let Some(exp_dev) = self.bt.expanded_phone_idx {
            let rows = self.active_settings_rows();
            if let Some(exp_row_i) = rows
                .iter()
                .position(|r| r.id == SettingRowId::CarPlayPairedDevice(exp_dev))
            {
                let exp_y_unscrolled = settings_row_screen_y_with_layout(
                    rows,
                    exp_row_i,
                    Some(exp_dev),
                    1.0,
                    0.0,
                    layout,
                );
                let bottom_y = exp_y_unscrolled + 84.0 - target_y;
                if bottom_y > 446.0 {
                    target_y += bottom_y - 446.0;
                } else if exp_y_unscrolled - target_y < layout.row_top {
                    target_y = (exp_y_unscrolled - layout.row_top).max(0.0);
                }
            }
        }
        self.springs.set_scroll_y.target = target_y;
        if snap {
            self.springs.set_scroll_y.snap(target_y);
            let row_y = layout.row_top + (self.set_row_idx as f32) * layout.row_pitch;
            self.springs.row_y.snap(row_y);
        }
    }

    pub(crate) fn has_active_slider_row(&self) -> bool {
        self.active_slider_norm().is_some()
    }

    pub(crate) fn active_slider_norm(&self) -> Option<f32> {
        if self.screen != Screen::Settings || self.set_zone != SettingsZone::Adjust {
            return None;
        }
        self.focused_slider_norm()
    }

    pub(crate) fn focused_slider_norm(&self) -> Option<f32> {
        let row = self.active_settings_rows().get(self.set_row_idx)?;
        match row.kind {
            SettingKind::Slider { val, min, max, .. } => {
                let span = (max - min).max(1) as f32;
                Some(((val - min) as f32 / span).clamp(0.0, 1.0))
            }
            _ => None,
        }
    }

    pub(crate) fn effective_day_mode(&self) -> bool {
        if let Some(SettingRow {
            kind: SettingKind::Cycle { idx, .. },
            ..
        }) = self.find_setting_row(SettingRowId::DisplayIllumination)
        {
            match *idx {
                1 => return false,
                2 => return true,
                _ => {}
            }
        }
        self.day_mode
    }

    pub(crate) fn audio_breath_enabled(&self) -> bool {
        matches!(
            self.find_setting_row(SettingRowId::DisplayAudioBreath),
            Some(SettingRow {
                kind: SettingKind::Toggle { on: true },
                ..
            })
        )
    }

    pub(crate) fn is_24h_enabled(&self) -> bool {
        matches!(
            self.find_setting_row(SettingRowId::DisplayTimeFormat),
            Some(SettingRow {
                kind: SettingKind::Cycle { idx: 1, .. },
                ..
            })
        )
    }

    pub(crate) fn compute_carplay_link_status(&self) -> CarPlayLinkStatus {
        if self.carplay_live {
            CarPlayLinkStatus::Connected
        } else if self.bt.carplay_fault.is_some() {
            CarPlayLinkStatus::Fault
        } else if self.paired_devices.is_empty() {
            CarPlayLinkStatus::NoDevicesPaired
        } else if (0..self.paired_devices.len()).any(|i| self.is_device_carplay_connecting(i))
            || self.bt.standby_wait_elapsed_s < STANDBY_RECONNECT_HINT_SECS
        {
            CarPlayLinkStatus::Connecting
        } else {
            CarPlayLinkStatus::WaitingForPhone
        }
    }

    pub(crate) fn target_colors(&self) -> TonePalette {
        if let Some(fixed) = tone_palette(self.tone) {
            return fixed;
        }
        let base = if self.screen == Screen::Reverse {
            self.prev_screen
        } else {
            self.screen
        };
        match base {
            Screen::Home => {
                if self.horizon.is_pairing_open() {
                    TonePalette {
                        col_a: [0.22, 0.52, 0.76],
                        col_b: [0.10, 0.24, 0.42],
                    }
                } else if self.home_idx == 0 && !self.carplay_live {
                    CARPLAY_STANDBY_PALETTE
                } else if self.home_idx == 1 && self.audio.source == AudioSource::Usb {
                    USB_AUDIO_PALETTE
                } else {
                    let item = &HOME_ITEMS[self.home_idx.min(HOME_ITEMS.len() - 1)];
                    TonePalette {
                        col_a: item.col_a,
                        col_b: item.col_b,
                    }
                }
            }
            Screen::CarPlayStandby => {
                if self.bt.standby_mode == StandbyMode::Pairing && self.bt.pairing.is_active() {
                    TonePalette {
                        col_a: HOME_ITEMS[0].col_a,
                        col_b: HOME_ITEMS[0].col_b,
                    }
                } else {
                    CARPLAY_STANDBY_PALETTE
                }
            }
            Screen::Fm => {
                if self.audio.source == AudioSource::Usb {
                    USB_AUDIO_PALETTE
                } else {
                    TonePalette {
                        col_a: HOME_ITEMS[HOME_STOP_FM].col_a,
                        col_b: HOME_ITEMS[HOME_STOP_FM].col_b,
                    }
                }
            }
            Screen::Maps => TonePalette {
                col_a: HOME_ITEMS[HOME_STOP_MAPS].col_a,
                col_b: HOME_ITEMS[HOME_STOP_MAPS].col_b,
            },
            Screen::Vehicle => TonePalette {
                col_a: HOME_ITEMS[HOME_STOP_VEHICLE].col_a,
                col_b: HOME_ITEMS[HOME_STOP_VEHICLE].col_b,
            },
            Screen::Settings | Screen::CarPlay | Screen::Reverse => TonePalette {
                col_a: HOME_ITEMS[HOME_STOP_SETTINGS].col_a,
                col_b: HOME_ITEMS[HOME_STOP_SETTINGS].col_b,
            },
        }
    }
}
