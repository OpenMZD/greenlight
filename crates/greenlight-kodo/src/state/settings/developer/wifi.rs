//! User-facing `Settings -> System -> Wi-Fi & Updates` sub-page (`NavRoute::SettingsWifi`).

use super::super::super::data::{SettingCategoryId, SettingRowId, StackStr};
use super::super::super::nav::NavRoute;
use super::super::super::{
    KodoEngine, RowText, Screen, SettingKind, SettingRow, SettingsRowAction, SettingsZone,
};

impl KodoEngine {
    /// Rebuild the 4-or-5-row zero-scroll `NavRoute::SettingsWifi` buffer in-place
    /// (zero heap allocations; `wifi_rows` is pre-allocated to capacity 5).
    pub(crate) fn rebuild_wifi_settings_rows(&mut self) {
        let on_wifi = self.nav_stack.top() == NavRoute::SettingsWifi;
        let prev_len = self.wifi_rows.len();
        let prev_row_idx = self.set_row_idx;
        let prev_id = if on_wifi {
            self.wifi_rows.get(self.set_row_idx).map(|r| r.id)
        } else {
            None
        };
        self.wifi_rows.clear();

        // Row 0 (fixed top): CarPlay Wi-Fi -> pushes `< CarPlay Wi-Fi` onto NavStack
        self.wifi_rows.push(SettingRow {
            id: SettingRowId::WifiCarPlay,
            label: RowText::Static("CarPlay Wi-Fi"),
            kind: SettingKind::Action {
                hint: RowText::Static("›"),
                action: SettingsRowAction::OpenPhonesSettings,
            },
        });

        // Row 1: Internet Wi-Fi Setup (clean chevron only; parked-only -> QR setup view)
        self.wifi_rows.push(SettingRow {
            id: SettingRowId::DevHomeWifiSetup,
            label: RowText::Static("Internet Wi-Fi Setup"),
            kind: SettingKind::Action {
                hint: RowText::Static("›"),
                action: SettingsRowAction::OpenDevHomeWifiSetup,
            },
        });

        // Row 2: Auto-Download Updates (Toggle)
        self.wifi_rows.push(SettingRow {
            id: SettingRowId::WifiAutoDownloadUpdates,
            label: RowText::Static("Auto-Download Updates"),
            kind: SettingKind::Toggle {
                on: self.dev.auto_download_updates,
            },
        });

        // Row 3: Share Diagnostics (Toggle)
        self.wifi_rows.push(SettingRow {
            id: SettingRowId::WifiShareDiagnostics,
            label: RowText::Static("Share Diagnostics"),
            kind: SettingKind::Toggle {
                on: self.dev.auto_upload,
            },
        });

        // Row 4: Forget Saved Wi-Fi (shown strictly when >= 1 network is saved)
        if self.dev.is_wifi_configured() {
            self.wifi_rows.push(SettingRow {
                id: SettingRowId::DevForgetHomeWifi,
                label: RowText::Static("Forget Saved Wi-Fi"),
                kind: SettingKind::Action {
                    hint: RowText::Static("›"),
                    action: SettingsRowAction::DevForgetHomeWifi,
                },
            });
        }

        if on_wifi {
            let row_count = self.wifi_rows.len();
            if let Some(target_id) = prev_id {
                if let Some(new_idx) = self.wifi_rows.iter().position(|r| r.id == target_id) {
                    self.set_row_idx = new_idx;
                } else {
                    self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
                }
            } else {
                self.set_row_idx = self.set_row_idx.min(row_count.saturating_sub(1));
            }
            if row_count != prev_len || self.set_row_idx != prev_row_idx {
                self.sync_settings_scroll(self.screen != Screen::Settings);
            }
        }
    }

    /// Push `NavRoute::SettingsWifi` onto `NavStack` (`[Home, Settings(System), SettingsWifi]`).
    pub(crate) fn open_wifi_and_updates(&mut self) {
        let Some(sys_idx) = self.category_index(SettingCategoryId::System) else {
            return;
        };
        self.collapse_expanded_phone(true);
        self.rebuild_wifi_settings_rows();
        self.set_cat_idx = sys_idx;
        self.set_zone = SettingsZone::Pane;
        self.set_row_idx = 0;
        self.set_scroll_idx = 0;
        self.nav_stack.reset_two_under_home(
            NavRoute::Settings(SettingCategoryId::System),
            NavRoute::SettingsWifi,
        );
        self.sync_settings_scroll(true);
        self.begin_settings_sub_transition(1, false, None);
    }

    /// Pop `NavRoute::SettingsWifi` back to `NavRoute::Settings(System)` with focus restored
    /// onto `SettingRowId::SystemWifiAndUpdates`.
    pub(crate) fn close_wifi_and_updates(&mut self) {
        if self.nav_stack.top() == NavRoute::SettingsDevWifiQr {
            self.close_dev_wifi_qr(None);
        }
        if self.nav_stack.top() == NavRoute::SettingsCarPlayWifi {
            self.collapse_expanded_phone(true);
            let _ = self.nav_stack.pop();
        }
        let popped_wifi = self.nav_stack.top() == NavRoute::SettingsWifi;
        if popped_wifi {
            let _ = self.nav_stack.pop();
        }
        let Some(sys_idx) = self.category_index(SettingCategoryId::System) else {
            self.nav_stack
                .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
            self.settle_settings_sub_transition();
            return;
        };
        if !matches!(self.nav_stack.top(), NavRoute::Settings(_)) {
            self.nav_stack
                .reset_to(NavRoute::Settings(SettingCategoryId::System));
        }
        self.set_cat_idx = sys_idx;
        self.set_zone = SettingsZone::Pane;
        self.set_row_idx = self.settings[sys_idx]
            .rows
            .iter()
            .position(|r| r.id == SettingRowId::SystemWifiAndUpdates)
            .unwrap_or(0);
        self.set_scroll_idx = 0;
        self.sync_settings_scroll(true);
        let exit_title = popped_wifi.then_some(NavRoute::SettingsWifi);
        self.begin_settings_sub_transition(-1, false, exit_title);
    }

    /// Push `NavRoute::SettingsCarPlayWifi` onto `NavStack`
    /// (`[Home, Settings(System), SettingsWifi, SettingsCarPlayWifi]`), preserving `System`
    /// and `Wi-Fi & Updates` underneath for true hierarchical Back navigation.
    pub(crate) fn open_phones_from_wifi(&mut self) {
        if self.category_index(SettingCategoryId::CarPlay).is_none() {
            return;
        }
        self.collapse_expanded_phone(true);
        self.set_scroll_inertia_vy = 0.0;
        self.set_zone = SettingsZone::Pane;
        self.set_row_idx = 0;
        self.set_scroll_idx = 0;
        self.nav_stack.reset_three_under_home(
            NavRoute::Settings(SettingCategoryId::System),
            NavRoute::SettingsWifi,
            NavRoute::SettingsCarPlayWifi,
        );
        self.sync_settings_scroll(true);
        self.begin_settings_sub_transition(1, true, None);
    }

    /// Pop `NavRoute::SettingsCarPlayWifi` back to `NavRoute::SettingsWifi`, restoring focus
    /// onto Row 0 (`SettingRowId::WifiCarPlay`).
    pub(crate) fn close_phones_from_wifi(&mut self) {
        self.collapse_expanded_phone(true);
        self.set_scroll_inertia_vy = 0.0;
        if self.nav_stack.top() == NavRoute::SettingsCarPlayWifi {
            let _ = self.nav_stack.pop();
        }
        if self.nav_stack.top() != NavRoute::SettingsWifi {
            self.nav_stack.reset_two_under_home(
                NavRoute::Settings(SettingCategoryId::System),
                NavRoute::SettingsWifi,
            );
        }
        if let Some(sys_idx) = self.category_index(SettingCategoryId::System) {
            self.set_cat_idx = sys_idx;
        }
        self.rebuild_wifi_settings_rows();
        self.set_zone = SettingsZone::Pane;
        self.set_row_idx = self
            .wifi_rows
            .iter()
            .position(|r| r.id == SettingRowId::WifiCarPlay)
            .unwrap_or(0);
        self.set_scroll_idx = 0;
        self.sync_settings_scroll(true);
        self.begin_settings_sub_transition(-1, true, None);
    }

    /// Zero-allocation contextual bottom whisper line (`y = 450`) for `NavRoute::SettingsWifi`.
    pub(super) fn wifi_footer_whisper(&self) -> Option<StackStr<96>> {
        let row = self.wifi_rows.get(self.set_row_idx)?;
        let mut out = StackStr::<96>::new();
        match row.id {
            SettingRowId::WifiCarPlay => {
                out.set_trunc("Wireless CarPlay phones and pairing");
            }
            SettingRowId::DevHomeWifiSetup => {
                out.set_trunc("Home and hotspot Wi-Fi for updates and logs");
            }
            SettingRowId::WifiAutoDownloadUpdates => {
                out.set_trunc("Downloads on home Wi-Fi, installs when parked");
            }
            SettingRowId::WifiShareDiagnostics => {
                out.set_trunc("Scrubbed logs only · no GPS, names, passwords, or VIN");
            }
            SettingRowId::DevForgetHomeWifi => {
                out.set_trunc("Clears all saved networks and certificates");
            }
            _ => return None,
        }
        Some(out)
    }
}
