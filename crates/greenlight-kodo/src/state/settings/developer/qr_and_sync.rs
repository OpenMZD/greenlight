//! Parked iPhone QR Internet Wi-Fi setup lifecycle, fail-closed interlocks, and hydration.

use super::super::super::data::{SettingCategoryId, SettingRowId};
use super::super::super::nav::NavRoute;
use super::super::super::{
    ConfirmKind, DEV_DEFAULT_AP_SSID, DEV_WIFI_QR_SAVED_HOLD_SECS, DevLiveSshState, DevLiveSshUi,
    DevQrPhase, DevSshAuthPromptUi, DevSyncConfigUi, DevUploadStatusUi, DevWifiSetupUi, KodoAction,
    KodoEngine, SettingsZone, SshAuthDecision,
};
use crate::qr::{QrMatrix, encode_setup_url};

/// Extract `"host"` or `"host:port"` from an HTTP(S) setup URL (UTF-8-safe ASCII scheme check,
/// stripping path, query, and fragment so setup tokens never leak into the visible host label).
pub(crate) fn extract_host_port(url: &str) -> Option<&str> {
    let bytes = url.as_bytes();
    let rest = if bytes
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
    {
        &url[7..]
    } else if bytes
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
    {
        &url[8..]
    } else {
        return None;
    };
    let host_port = rest.split(['/', '?', '#']).next()?;
    if host_port.is_empty() {
        None
    } else {
        Some(host_port)
    }
}

impl KodoEngine {
    /// Open parked-only `NavRoute::SettingsDevWifiQr` under `NavRoute::SettingsWifi` and emit
    /// `KodoAction::StartDevWifiSetup`.
    pub(crate) fn open_dev_wifi_qr(&mut self) {
        if self.is_dev_parked_interlock_blocked() {
            self.set_status_notice_for("Shift to Park to set up Internet Wi-Fi", 3.0);
            return;
        }
        self.dev.qr.phase = DevQrPhase::Waiting;
        self.dev.qr.session_active = true;
        self.dev.qr.encode_failed = false;
        self.dev.qr.saved_hold_s = 0.0;
        self.dev.qr.error.clear();
        self.dev.qr.host_port.clear();
        self.dev.qr.matrix = QrMatrix::empty();
        if self.dev.qr.ap_ssid.is_empty() {
            self.dev.qr.ap_ssid.set_trunc(DEV_DEFAULT_AP_SSID);
        }
        self.nav_stack.reset_three_under_home(
            NavRoute::Settings(SettingCategoryId::System),
            NavRoute::SettingsWifi,
            NavRoute::SettingsDevWifiQr,
        );
        self.begin_settings_sub_transition(1, true, None);
        self.push_action(KodoAction::StartDevWifiSetup);
    }

    /// Close `NavRoute::SettingsDevWifiQr` cleanly back to `SettingsWifi`, emitting a single
    /// `KodoAction::StopDevWifiSetup` if a setup session was active.
    pub(crate) fn close_dev_wifi_qr(&mut self, notice: Option<&'static str>) {
        let was_active = self.dev.qr.session_active;
        let was_on_qr = self.nav_stack.top() == NavRoute::SettingsDevWifiQr;
        self.dev.qr.session_active = false;
        self.dev.qr.encode_failed = false;
        self.dev.qr.phase = DevQrPhase::Inactive;
        self.dev.qr.saved_hold_s = 0.0;
        self.dev.qr.error.clear();
        if was_on_qr {
            let _ = self.nav_stack.pop();
        }
        if self.nav_stack.top() == NavRoute::SettingsWifi {
            self.rebuild_wifi_settings_rows();
            self.set_zone = SettingsZone::Pane;
            self.set_row_idx = self
                .wifi_rows
                .iter()
                .position(|r| r.id == SettingRowId::DevHomeWifiSetup)
                .unwrap_or(1);
            self.sync_settings_scroll(true);
            if was_on_qr {
                self.begin_settings_sub_transition(-1, true, None);
            }
        }
        if was_active {
            self.push_action(KodoAction::StopDevWifiSetup);
        }
        if let Some(msg) = notice {
            self.set_status_notice_for(msg, 3.0);
        }
    }

    /// Fail-closed teardown of an active QR setup session on unparked/moving, Reverse, sleep,
    /// or screen departure.
    pub(crate) fn abort_dev_wifi_qr_if_active(&mut self, notice: Option<&'static str>) {
        if self.nav_stack.top() == NavRoute::SettingsDevWifiQr || self.dev.qr.session_active {
            self.close_dev_wifi_qr(notice);
        }
    }

    /// Fail-closed dismissal of any active or paused ADB-style SSH approval prompt, emitting
    /// `KodoAction::RespondDevSshAuth { request_id, decision: Deny }` for each dismissed request.
    pub(crate) fn deny_ssh_auth_if_open(&mut self) {
        let active_id = match self.modals.active() {
            Some(ConfirmKind::ApproveSshKey(p)) => Some(p.request_id),
            _ => None,
        };
        let paused_id = match self.modals.paused() {
            Some(ConfirmKind::ApproveSshKey(p)) => Some(p.request_id),
            _ => None,
        };
        if active_id.is_none() && paused_id.is_none() {
            return;
        }
        self.modals
            .dismiss_matching(|k| matches!(k, ConfirmKind::ApproveSshKey(_)));
        if let Some(request_id) = active_id {
            self.push_action(KodoAction::RespondDevSshAuth {
                request_id,
                decision: SshAuthDecision::Deny,
            });
        }
        if let Some(request_id) = paused_id
            && Some(request_id) != active_id
        {
            self.push_action(KodoAction::RespondDevSshAuth {
                request_id,
                decision: SshAuthDecision::Deny,
            });
        }
    }

    /// Fail-closed teardown of parked-only Home Wi-Fi SSH Debug and any open SSH approval window.
    pub(crate) fn stop_dev_live_ssh_if_active(&mut self) {
        let had_window = self.dev.ssh_auth_window_s > 0.0;
        self.dev.ssh_auth_window_s = 0.0;
        self.deny_ssh_auth_if_open();
        if matches!(
            self.dev.live_ssh_state,
            DevLiveSshState::Connecting | DevLiveSshState::Active
        ) {
            self.dev.live_ssh_state = DevLiveSshState::Off;
            self.dev.live_ssh_ip.clear();
            self.dev.live_ssh_error.clear();
            self.push_action(KodoAction::SetDevLiveSshDebug { enabled: false });
            self.rebuild_dev_settings_rows();
        } else if had_window {
            self.rebuild_dev_settings_rows();
        }
    }

    /// Enforce fail-closed motion interlocks: close QR setup if driving and disable Live SSH Debug.
    pub(crate) fn handle_dev_motion_interlock(&mut self) {
        self.abort_dev_wifi_qr_if_active(Some("Wi-Fi setup closed while driving"));
        self.stop_dev_live_ssh_if_active();
    }

    /// Advance rolling 3.0 s version-tap timer, active 60 s SSH auth window, and brief post-save hold.
    pub(crate) fn step_dev_timers(&mut self, dt: f32) {
        if self.dev.version_tap_timer_s > 0.0 {
            self.dev.version_tap_timer_s = (self.dev.version_tap_timer_s - dt).max(0.0);
            if self.dev.version_tap_timer_s == 0.0 {
                self.dev.version_tap_count = 0;
            }
        }
        if self.dev.ssh_auth_window_s > 0.0 {
            let prev_secs = self.dev.ssh_auth_window_s.ceil() as u16;
            self.dev.ssh_auth_window_s = (self.dev.ssh_auth_window_s - dt).max(0.0);
            let next_secs = self.dev.ssh_auth_window_s.ceil() as u16;
            if prev_secs != next_secs {
                self.refresh_dev_ssh_auth_row_hint();
            }
        }
        if self.nav_stack.top() != NavRoute::SettingsDevWifiQr {
            return;
        }
        if self.dev.qr.phase == DevQrPhase::Saved && self.dev.qr.saved_hold_s > 0.0 {
            self.dev.qr.saved_hold_s = (self.dev.qr.saved_hold_s - dt).max(0.0);
            if self.dev.qr.saved_hold_s == 0.0 {
                self.close_dev_wifi_qr(None);
            }
        }
    }

    /// Apply hydrated `KodoInput::DevSyncConfigSnapshot`.
    pub(crate) fn handle_dev_sync_config_snapshot(&mut self, snap: DevSyncConfigUi) {
        let prev_enabled = self.dev.enabled;
        self.dev.enabled = snap.developer_mode;
        self.dev.auto_download_updates = snap.auto_download_updates;
        self.dev.auto_upload = snap.auto_upload_logs;
        self.dev.configured_ssid = snap.configured_ssid;
        self.dev.saved_network_count = if snap.saved_network_count > 0 {
            snap.saved_network_count
        } else {
            u8::from(!snap.configured_ssid.is_empty())
        };
        self.dev.ssh_configured = snap.ssh_configured || snap.trusted_ssh_count > 0;
        self.dev.trusted_ssh_count = snap.trusted_ssh_count;
        self.dev.queued_drives = snap.queued_drives;
        self.dev.manual_upload_transport = snap.manual_upload_transport;
        if !snap.ap_ssid.is_empty() {
            self.dev.qr.ap_ssid = snap.ap_ssid;
        }
        // Disabling Developer Options closes only dev-only screens/SSH; user-facing Wi-Fi &
        // Updates and Internet Wi-Fi QR setup remain available to all owners.
        if !self.dev.enabled {
            self.dev.ssh_reachable_ips.clear();
            self.dev.ssh_auth_error.clear();
            self.deny_ssh_auth_if_open();
            self.stop_dev_live_ssh_if_active();
            if self.nav_stack.top() == NavRoute::SettingsDeveloper {
                self.close_developer_options();
            }
        }
        if !self.dev.is_wifi_configured() {
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::ForgetHomeWifi));
        }
        if prev_enabled != self.dev.enabled {
            self.rebuild_system_settings_rows_preserving_focus();
        }
        self.rebuild_wifi_settings_rows();
        self.rebuild_dev_settings_rows();
    }

    /// Apply live `KodoInput::DevWifiSetupUpdate` (encodes QR matrix once on token URL receipt).
    pub(crate) fn handle_dev_wifi_setup_update(&mut self, upd: DevWifiSetupUi) {
        if !upd.ap_ssid.is_empty() {
            self.dev.qr.ap_ssid = upd.ap_ssid;
        }
        let on_qr = self.nav_stack.top() == NavRoute::SettingsDevWifiQr;
        let qr_open = self.dev.qr.session_active || on_qr;
        if !qr_open {
            // Ignore stale in-flight daemon status packets after Cancel/driving/timeout, while
            // still capturing a late `Saved` credential completion so Wi-Fi/Developer rows stay synced.
            if upd.phase == DevQrPhase::Saved {
                if !upd.saved_ssid.is_empty() {
                    self.dev.configured_ssid = upd.saved_ssid;
                    self.dev.saved_network_count = self.dev.saved_network_count.max(1);
                }
                self.dev.ssh_configured = upd.ssh_configured;
                self.rebuild_wifi_settings_rows();
                self.rebuild_dev_settings_rows();
            }
            return;
        }
        if !upd.host_port.is_empty() {
            self.dev.qr.host_port = upd.host_port;
        } else if let Some(hp) = extract_host_port(upd.url.as_str()) {
            self.dev.qr.host_port.set_trunc(hp);
        }
        if !upd.url.is_empty() {
            match encode_setup_url(upd.url.as_str()) {
                Some(mat) => {
                    self.dev.qr.matrix = mat;
                    self.dev.qr.encode_failed = false;
                }
                None => {
                    self.dev.qr.matrix = QrMatrix::empty();
                    self.dev.qr.encode_failed = true;
                }
            }
        }
        self.dev.qr.phase = upd.phase;
        match upd.phase {
            DevQrPhase::Inactive => {
                self.dev.qr.session_active = false;
                if on_qr {
                    self.close_dev_wifi_qr(None);
                }
            }
            DevQrPhase::Waiting | DevQrPhase::PageOpened => {
                self.dev.qr.error.clear();
            }
            DevQrPhase::Saved => {
                self.dev.qr.error.clear();
                self.dev.qr.saved_hold_s = DEV_WIFI_QR_SAVED_HOLD_SECS;
                if !upd.saved_ssid.is_empty() {
                    self.dev.configured_ssid = upd.saved_ssid;
                    self.dev.saved_network_count = self.dev.saved_network_count.max(1);
                }
                self.dev.ssh_configured = upd.ssh_configured;
                self.rebuild_wifi_settings_rows();
                self.rebuild_dev_settings_rows();
            }
            DevQrPhase::Failed => {
                self.dev.qr.error = upd.error;
            }
        }
    }

    /// Apply live `KodoInput::DevUploadStatusUpdate`.
    pub(crate) fn handle_dev_upload_status_update(&mut self, upd: DevUploadStatusUi) {
        self.dev.upload_state = upd.state;
        self.dev.queued_drives = upd.queued_drives;
        self.dev.upload_age = upd.last_upload_age;
        self.dev.upload_detail = upd.detail;
        self.rebuild_dev_settings_rows();
    }

    /// Apply live `KodoInput::DevLiveSshUpdate` (Home Wi-Fi STA state + standing SSH IPs/window).
    pub(crate) fn handle_dev_live_ssh_update(&mut self, upd: DevLiveSshUi) {
        let prev_win = self.dev.ssh_auth_window_s;
        self.dev.live_ssh_state = upd.state;
        self.dev.live_ssh_ip = upd.ip_addr;
        self.dev.ssh_reachable_ips = upd.reachable_ips;
        self.dev.live_ssh_error = upd.error;
        self.dev.ssh_auth_error = upd.ssh_auth_error;
        if let Some(count) = upd.trusted_ssh_count {
            self.dev.trusted_ssh_count = count;
            if count > 0 {
                self.dev.ssh_configured = true;
            }
        }
        self.dev.ssh_auth_window_s = f32::from(upd.auth_window_remaining_s);
        if prev_win > 0.0 && upd.auth_window_remaining_s == 0 {
            self.deny_ssh_auth_if_open();
        }
        self.rebuild_dev_settings_rows();
    }

    /// Handle incoming parked-only ADB-style SSH key/CA approval prompt from `greenlight-daemon`.
    /// Immediately denies fail-closed if the vehicle is unparked/moving, in Reverse, asleep,
    /// or running a blocking Step-3 lifecycle op.
    pub(crate) fn handle_dev_ssh_auth_prompt(&mut self, prompt: DevSshAuthPromptUi) {
        if self.is_dev_parked_interlock_blocked()
            || !self.sleep.is_awake()
            || self.is_lifecycle_op_blocking_input()
        {
            self.push_action(KodoAction::RespondDevSshAuth {
                request_id: prompt.request_id,
                decision: SshAuthDecision::Deny,
            });
            return;
        }
        self.open_confirm(ConfirmKind::ApproveSshKey(prompt));
    }

    /// Handle daemon-initiated timeout/cancel dismissal of an active or paused SSH approval prompt
    /// without echoing a redundant `RespondDevSshAuth` back to the daemon.
    pub(crate) fn handle_dev_ssh_auth_prompt_dismissed(&mut self, request_id: u64) {
        let was_active = matches!(
            self.modals.active(),
            Some(ConfirmKind::ApproveSshKey(p)) if p.request_id == request_id
        );
        let was_paused = matches!(
            self.modals.paused(),
            Some(ConfirmKind::ApproveSshKey(p)) if p.request_id == request_id
        );
        if !was_active && !was_paused {
            return;
        }
        self.modals.dismiss_matching(
            |k| matches!(k, ConfirmKind::ApproveSshKey(p) if p.request_id == request_id),
        );
        self.sync_critical_warning_modal();
        self.sync_frame_immediate();
    }
}
