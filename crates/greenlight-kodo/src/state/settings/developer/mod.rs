//! Developer Options 7-tap unlock, 3-row dev-only sub-page builder, row actions, and footer copy.

mod qr_and_sync;
mod wifi;
#[cfg(test)]
pub(crate) use qr_and_sync::extract_host_port;

use core::fmt::Write as _;

use super::super::data::{SettingCategoryId, SettingRowId, StackStr};
use super::super::nav::NavRoute;
use super::super::{
    DEV_SSH_AUTH_WINDOW_DEFAULT_SECS, DEV_VERSION_TAP_WINDOW_SECS, DEV_VERSION_UNLOCK_TAPS,
    DevLiveSshState, DevSettingsState, DevUploadState, KodoAction, KodoEngine, RowText, Screen,
    SettingKind, SettingRow, SettingsRowAction, SettingsZone,
};

impl KodoEngine {
    /// Read-only view of Wi-Fi, Updates, QR setup, diagnostics upload, and live SSH debug state.
    #[inline]
    pub fn dev_state(&self) -> &DevSettingsState {
        &self.dev
    }

    /// True when parked-only Wi-Fi / Developer actions (Internet Wi-Fi Setup, Upload Diagnostics,
    /// SSH Debug, Authorize SSH Key) must be inhibited.
    #[inline]
    pub(crate) fn is_dev_parked_interlock_blocked(&self) -> bool {
        self.reverse.hw_engaged
            || self.screen == Screen::Reverse
            || self.is_vehicle_unparked_for_interlock()
    }

    /// Right-aligned disabled badge for parked-only Wi-Fi & Developer rows
    /// (`"Park Required"` when unparked; `DevAuthorizeSsh` is directly tappable while parked).
    pub(crate) fn dev_row_disabled_badge(&self, id: SettingRowId) -> Option<&'static str> {
        match id {
            SettingRowId::DevHomeWifiSetup
            | SettingRowId::DevUploadLogsNow
            | SettingRowId::DevLiveSshDebug
            | SettingRowId::DevAuthorizeSsh
                if self.is_dev_parked_interlock_blocked() =>
            {
                Some("Park Required")
            }
            _ => None,
        }
    }

    /// Handle one activation (Commander Push or Touch tap) on `SettingRowId::SystemOsVersion`.
    /// Taps 1..=3 stay silent; taps 4..=6 show countdown notices; tap 7 unlocks Developer Options.
    pub(crate) fn on_system_os_version_tap(&mut self) {
        if self.dev.enabled {
            return;
        }
        self.dev.version_tap_timer_s = DEV_VERSION_TAP_WINDOW_SECS;
        self.dev.version_tap_count = self.dev.version_tap_count.saturating_add(1);
        let remaining = DEV_VERSION_UNLOCK_TAPS.saturating_sub(self.dev.version_tap_count);
        match remaining {
            0 => {
                self.dev.enabled = true;
                self.dev.version_tap_count = 0;
                self.dev.version_tap_timer_s = 0.0;
                self.push_action(KodoAction::SetDeveloperMode { enabled: true });
                self.set_status_notice_for("Developer Options enabled", 3.0);
                self.rebuild_system_settings_rows_preserving_focus();
                self.rebuild_dev_settings_rows();
            }
            1 => self.set_status_notice_for("1 more tap for Developer Options", 2.0),
            2 => self.set_status_notice_for("2 more taps for Developer Options", 2.0),
            3 => self.set_status_notice_for("3 more taps for Developer Options", 2.0),
            _ => {}
        }
    }

    /// Rebuild the 3-row zero-scroll dev-only `NavRoute::SettingsDeveloper` buffer in-place
    /// (zero heap allocations; `dev_rows` is pre-allocated to capacity 3).
    pub(crate) fn rebuild_dev_settings_rows(&mut self) {
        let on_dev = self.nav_stack.top() == NavRoute::SettingsDeveloper;
        let prev_len = self.dev_rows.len();
        let prev_row_idx = self.set_row_idx;
        let prev_id = if on_dev {
            self.dev_rows.get(self.set_row_idx).map(|r| r.id)
        } else {
            None
        };
        self.dev_rows.clear();

        // Row 0: Home Wi-Fi SSH Debug (Action with live right status hint)
        let ssh_hint = self.format_dev_ssh_hint();
        self.dev_rows.push(SettingRow {
            id: SettingRowId::DevLiveSshDebug,
            label: RowText::Static("Home Wi-Fi SSH Debug"),
            kind: SettingKind::Action {
                hint: ssh_hint,
                action: SettingsRowAction::ToggleDevLiveSshDebug,
            },
        });

        // Row 1: Authorize New SSH Key (60 s ADB window directly available while parked in Dev Mode)
        let auth_hint = self.format_dev_ssh_auth_hint();
        self.dev_rows.push(SettingRow {
            id: SettingRowId::DevAuthorizeSsh,
            label: RowText::Static("Authorize New SSH Key"),
            kind: SettingKind::Action {
                hint: auth_hint,
                action: SettingsRowAction::OpenDevSshAuthWindow,
            },
        });

        // Row 2: Upload Diagnostics Now (uses any saved slot including On Demand hotspots while parked)
        let upload_hint = self.format_dev_upload_hint();
        self.dev_rows.push(SettingRow {
            id: SettingRowId::DevUploadLogsNow,
            label: RowText::Static("Upload Diagnostics Now"),
            kind: SettingKind::Action {
                hint: upload_hint,
                action: SettingsRowAction::DevUploadLogsNow,
            },
        });

        if on_dev {
            let row_count = self.dev_rows.len();
            if let Some(target_id) = prev_id {
                if let Some(new_idx) = self.dev_rows.iter().position(|r| r.id == target_id) {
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

    /// Update only the `DevAuthorizeSsh` countdown hint in-place (1 Hz) without disturbing
    /// `set_scroll_y`, `set_scroll_idx`, or active touch-scroll inertia.
    pub(super) fn refresh_dev_ssh_auth_row_hint(&mut self) {
        let auth_hint = self.format_dev_ssh_auth_hint();
        if let Some(row) = self
            .dev_rows
            .iter_mut()
            .find(|r| r.id == SettingRowId::DevAuthorizeSsh)
            && let SettingKind::Action { hint, .. } = &mut row.kind
        {
            *hint = auth_hint;
        }
    }

    fn format_dev_upload_hint(&self) -> RowText {
        match self.dev.upload_state {
            DevUploadState::Idle => {
                if self.dev.queued_drives > 0 {
                    let mut h = StackStr::<48>::new();
                    let _ = write!(h, "{} queued  ›", self.dev.queued_drives);
                    RowText::Dynamic(h)
                } else {
                    RowText::Static("Ready  ›")
                }
            }
            DevUploadState::Connecting => RowText::Static("Connecting…"),
            DevUploadState::Uploading => RowText::Static("Uploading…"),
            DevUploadState::Uploaded => {
                if self.dev.upload_age.is_empty() {
                    RowText::Static("Uploaded")
                } else {
                    let mut h = StackStr::<48>::new();
                    let _ = write!(h, "Uploaded {}", self.dev.upload_age.as_str());
                    RowText::Dynamic(h)
                }
            }
            DevUploadState::Failed => RowText::Static("Failed"),
        }
    }

    fn format_dev_ssh_hint(&self) -> RowText {
        match self.dev.live_ssh_state {
            DevLiveSshState::Off | DevLiveSshState::Failed => RowText::Static("Off"),
            DevLiveSshState::Connecting => RowText::Static("Connecting…"),
            DevLiveSshState::Active => {
                if self.dev.live_ssh_ip.is_empty() {
                    RowText::Static("Active")
                } else {
                    RowText::Dynamic(StackStr::from_str_trunc(self.dev.live_ssh_ip.as_str()))
                }
            }
        }
    }

    fn format_dev_ssh_auth_hint(&self) -> RowText {
        let secs = self.dev.ssh_auth_window_s.ceil() as u16;
        if secs > 0 {
            let mut h = StackStr::<48>::new();
            let _ = write!(h, "Open · {secs}s");
            RowText::Dynamic(h)
        } else {
            RowText::Static("Start 60s Window  ›")
        }
    }

    /// Push `NavRoute::SettingsDeveloper` onto `NavStack` (`[Home, Settings(System), SettingsDeveloper]`).
    pub(crate) fn open_developer_options(&mut self) {
        if !self.dev.enabled {
            return;
        }
        let Some(sys_idx) = self.category_index(SettingCategoryId::System) else {
            return;
        };
        self.collapse_expanded_phone(true);
        self.rebuild_dev_settings_rows();
        self.set_cat_idx = sys_idx;
        self.set_zone = SettingsZone::Pane;
        self.set_row_idx = 0;
        self.set_scroll_idx = 0;
        self.nav_stack.reset_two_under_home(
            NavRoute::Settings(SettingCategoryId::System),
            NavRoute::SettingsDeveloper,
        );
        self.sync_settings_scroll(true);
    }

    /// Pop `NavRoute::SettingsDeveloper` back to `NavRoute::Settings(System)` with focus restored
    /// onto `SettingRowId::SystemDeveloperOptions`.
    pub(crate) fn close_developer_options(&mut self) {
        if self.nav_stack.top() == NavRoute::SettingsDeveloper {
            let _ = self.nav_stack.pop();
        }
        let Some(sys_idx) = self.category_index(SettingCategoryId::System) else {
            self.nav_stack
                .reset_to(NavRoute::Settings(self.current_settings_cat_id()));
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
            .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
            .unwrap_or(0);
        self.set_scroll_idx = 0;
        self.sync_settings_scroll(true);
    }

    /// Trigger parked-only `KodoAction::TriggerDevUploadNow` with fail-closed validation.
    pub(crate) fn trigger_dev_upload_now(&mut self) {
        if self.is_dev_parked_interlock_blocked() {
            self.set_status_notice_for("Shift to Park to upload diagnostics", 3.0);
            return;
        }
        if !self.dev.is_wifi_configured() {
            self.set_status_notice_for("Set up Internet Wi-Fi first", 3.0);
            return;
        }
        if matches!(
            self.dev.upload_state,
            DevUploadState::Connecting | DevUploadState::Uploading
        ) {
            return;
        }
        self.push_action(KodoAction::TriggerDevUploadNow);
    }

    /// Toggle parked-only Home Wi-Fi SSH Debug (always permits turning Off; turning On requires
    /// Parked + Internet Wi-Fi configured; standing SSH continues on other interfaces when keys exist).
    pub(crate) fn toggle_dev_live_ssh_debug(&mut self) {
        if matches!(
            self.dev.live_ssh_state,
            DevLiveSshState::Connecting | DevLiveSshState::Active
        ) {
            self.push_action(KodoAction::SetDevLiveSshDebug { enabled: false });
            return;
        }
        if self.is_dev_parked_interlock_blocked() {
            self.set_status_notice_for("Shift to Park for Home Wi-Fi SSH Debug", 3.0);
            return;
        }
        if !self.dev.is_wifi_configured() {
            self.set_status_notice_for("Set up Internet Wi-Fi first", 3.0);
            return;
        }
        self.push_action(KodoAction::SetDevLiveSshDebug { enabled: true });
    }

    /// Open a bounded 60 s parked-only ADB-style SSH key/CA authorization window directly in
    /// Developer Mode across all active interfaces (eth0, CarPlay AP, Home STA, wlan1).
    pub(crate) fn open_dev_ssh_auth_window(&mut self) {
        if !self.dev.enabled {
            return;
        }
        if self.is_dev_parked_interlock_blocked() {
            self.set_status_notice_for("Shift to Park to authorize SSH", 3.0);
            return;
        }
        self.dev.ssh_auth_error.clear();
        self.dev.ssh_auth_window_s = f32::from(DEV_SSH_AUTH_WINDOW_DEFAULT_SECS);
        self.push_action(KodoAction::OpenDevSshAuthWindow {
            duration_secs: DEV_SSH_AUTH_WINDOW_DEFAULT_SECS,
        });
        self.rebuild_dev_settings_rows();
    }

    /// Execute confirmed `ConfirmKind::ForgetHomeWifi`: emit action, clear saved Wi-Fi slots, rebuild rows.
    pub(crate) fn confirm_forget_home_wifi(&mut self) {
        self.dev.configured_ssid.clear();
        self.dev.saved_network_count = 0;
        self.dev.ssh_configured = false;
        self.dev.trusted_ssh_count = 0;
        self.dev.live_ssh_state = DevLiveSshState::Off;
        self.dev.live_ssh_ip.clear();
        self.dev.ssh_reachable_ips.clear();
        self.dev.live_ssh_error.clear();
        self.dev.ssh_auth_error.clear();
        self.dev.ssh_auth_window_s = 0.0;
        self.deny_ssh_auth_if_open();
        self.push_action(KodoAction::ForgetDevHomeWifi);
        self.rebuild_wifi_settings_rows();
        self.rebuild_dev_settings_rows();
    }

    /// Zero-allocation contextual bottom whisper line (`y = 448`) for `NavRoute::SettingsWifi`
    /// and `NavRoute::SettingsDeveloper`.
    pub fn dev_footer_whisper(&self) -> Option<StackStr<96>> {
        match self.nav_stack.top() {
            NavRoute::SettingsWifi => self.wifi_footer_whisper(),
            NavRoute::SettingsDeveloper => {
                let row = self.dev_rows.get(self.set_row_idx)?;
                let mut out = StackStr::<96>::new();
                match row.id {
                    SettingRowId::DevLiveSshDebug => self.write_ssh_footer_whisper(&mut out),
                    SettingRowId::DevAuthorizeSsh => self.write_ssh_auth_footer_whisper(&mut out),
                    SettingRowId::DevUploadLogsNow => self.write_upload_footer_whisper(&mut out),
                    _ => return None,
                }
                Some(out)
            }
            _ => None,
        }
    }

    fn write_upload_footer_whisper(&self, out: &mut StackStr<96>) {
        match self.dev.upload_state {
            DevUploadState::Failed => {
                if self.dev.upload_detail.is_empty() {
                    out.set_trunc("Upload failed · press to retry");
                } else {
                    let _ = write!(out, "{}", self.dev.upload_detail.as_str());
                }
            }
            DevUploadState::Connecting => out.set_trunc("Connecting to saved Wi-Fi…"),
            DevUploadState::Uploading => out.set_trunc("Uploading scrubbed drive diagnostics…"),
            DevUploadState::Uploaded => {
                if !self.dev.upload_detail.is_empty() {
                    let _ = write!(out, "{}", self.dev.upload_detail.as_str());
                } else if !self.dev.upload_age.is_empty() {
                    let _ = write!(
                        out,
                        "Uploaded {} · uses any saved slot while parked",
                        self.dev.upload_age.as_str()
                    );
                } else {
                    out.set_trunc("Uses any saved Wi-Fi or On Demand hotspot while parked");
                }
            }
            DevUploadState::Idle => {
                if self.dev.queued_drives > 0 {
                    let noun = if self.dev.queued_drives == 1 {
                        "drive"
                    } else {
                        "drives"
                    };
                    let _ = write!(
                        out,
                        "{} {} queued · uses any saved slot while parked",
                        self.dev.queued_drives, noun
                    );
                } else {
                    out.set_trunc("Uses any saved Wi-Fi or On Demand hotspot while parked");
                }
            }
        }
    }

    fn write_ssh_footer_whisper(&self, out: &mut StackStr<96>) {
        match self.dev.live_ssh_state {
            DevLiveSshState::Active => {
                if self.dev.live_ssh_ip.is_empty() {
                    out.set_trunc("Live SSH active · tap or drive to return to CarPlay AP");
                } else {
                    let _ = write!(
                        out,
                        "ssh root@{} · tap or drive for CarPlay AP",
                        self.dev.live_ssh_ip.as_str()
                    );
                }
            }
            DevLiveSshState::Connecting => {
                out.set_trunc("Joining home Wi-Fi for live SSH debug…");
            }
            DevLiveSshState::Failed => {
                if self.dev.live_ssh_error.is_empty() {
                    out.set_trunc("SSH debug failed · press to retry while parked");
                } else {
                    let _ = write!(out, "{}", self.dev.live_ssh_error.as_str());
                }
            }
            DevLiveSshState::Off => {
                let ips = self.dev.ssh_reachable_ips.as_str();
                let count = self.dev.effective_trusted_ssh_count();
                if !self.dev.can_enable_live_ssh() {
                    if count > 0 && !ips.is_empty() {
                        if ips.contains(" · ") {
                            let _ = write!(out, "SSH: {ips} · add Wi-Fi");
                        } else {
                            let _ = write!(out, "SSH ready: {ips} · add Wi-Fi for Home LAN");
                        }
                    } else {
                        out.set_trunc("Set up Internet Wi-Fi in Wi-Fi & Updates first");
                    }
                } else if count > 0 && !ips.is_empty() {
                    if ips.contains(" · ") {
                        let _ = write!(out, "SSH: {ips} · tap for Wi-Fi");
                    } else {
                        let _ = write!(out, "SSH ready: {ips} · tap for Home Wi-Fi");
                    }
                } else {
                    out.set_trunc("Key-only SSH over Auto Wi-Fi while parked (dev debug)");
                }
            }
        }
    }

    fn write_ssh_auth_footer_whisper(&self, out: &mut StackStr<96>) {
        if self.dev.ssh_auth_window_s == 0.0 && !self.dev.ssh_auth_error.is_empty() {
            let _ = write!(out, "{}", self.dev.ssh_auth_error.as_str());
            return;
        }
        let count = self.dev.effective_trusted_ssh_count();
        let noun = if count == 1 {
            "trusted key/CA"
        } else {
            "trusted keys/CAs"
        };
        let ips = self.dev.primary_ssh_display_ips();
        if self.dev.ssh_auth_window_s > 0.0 {
            if ips.is_empty() {
                let _ = write!(out, "Connect via SSH now to approve · {count} {noun}");
            } else if ips.contains(" · ") {
                let _ = write!(out, "ssh root@ {ips} · {count} trusted");
            } else {
                let _ = write!(out, "ssh root@{ips} now · {count} {noun}");
            }
        } else if count > 0 && !ips.is_empty() {
            if ips.contains(" · ") {
                let _ = write!(out, "SSH on {ips} · {count} trusted");
            } else {
                let _ = write!(out, "SSH on {ips} · {count} {noun}");
            }
        } else if count > 0 {
            let _ = write!(out, "60 s ADB key-approval window · {count} {noun}");
        } else if !ips.is_empty() {
            let _ = write!(out, "60 s SSH window · {ips}");
        } else {
            out.set_trunc("Opens a 60 s ADB key-approval window while parked");
        }
    }
}
