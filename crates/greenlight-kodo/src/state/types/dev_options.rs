//! Zero-allocation Developer Options, Home Wi-Fi QR setup, log upload, and live SSH debug types.

use super::super::data::StackStr;
use crate::qr::QrMatrix;

/// Default CarPlay SoftAP fallback SSID displayed when the daemon has not supplied the car's
/// derived SoftAP SSID yet.
pub const DEV_DEFAULT_AP_SSID: &str = "Mazda Greenlight Wi-Fi";
/// Brief confirmation hold (`1.6 s`) after `DevQrPhase::Saved` before returning to Wi-Fi & Updates.
pub const DEV_WIFI_QR_SAVED_HOLD_SECS: f32 = 1.6;
/// Rolling inter-tap window (`3.0 s`) for the 7-tap `SystemOsVersion` Developer Options unlock.
pub const DEV_VERSION_TAP_WINDOW_SECS: f32 = 3.0;
/// Number of taps on `SettingRowId::SystemOsVersion` required to unlock Developer Options.
pub const DEV_VERSION_UNLOCK_TAPS: u8 = 7;
/// Default bounded ADB-style SSH key/CA authorization window (`60 s`).
pub const DEV_SSH_AUTH_WINDOW_DEFAULT_SECS: u16 = 60;

/// User decision for an ADB-style on-screen SSH key or OpenSSH CA approval prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshAuthDecision {
    Deny,
    AllowOnce,
    AlwaysAllow,
}

/// Zero-allocation payload for `ConfirmKind::ApproveSshKey` / `KodoInput::DevSshAuthPrompt`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DevSshAuthPromptUi {
    pub request_id: u64,
    pub is_ca_cert: bool,
    pub key_type: StackStr<32>,
    pub fingerprint: StackStr<64>,
    pub principal_hint: StackStr<48>,
}

/// Live phase of the ephemeral iPhone QR Home Wi-Fi & SSH setup view (`NavRoute::SettingsDevWifiQr`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DevQrPhase {
    #[default]
    Inactive,
    Waiting,
    PageOpened,
    Saved,
    Failed,
}

/// Live state of RAM/queued drive log uploads to the configured home server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DevUploadState {
    #[default]
    Idle,
    Connecting,
    Uploading,
    Uploaded,
    Failed,
}

/// Live state of parked-only Home Wi-Fi SSH Debug mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DevLiveSshState {
    #[default]
    Off,
    Connecting,
    Active,
    Failed,
}

/// Verified hardware Wi-Fi topology governing manual parked diagnostic uploads on the dash.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ManualUploadTransport {
    /// Stock single-radio `wlan0`: active CarPlay SoftAP is never torn down; tapping Upload
    /// Diagnostics opens Companion QR directly for zero-disruption phone LTE/5G relay.
    #[default]
    CompanionRelayOnly,
    /// Dual-radio (`wlan0` + dedicated secondary USB `wlan1`): manual parked uploads run directly
    /// over `wlan1` without disrupting `wlan0` CarPlay SoftAP.
    DedicatedSecondaryWifi,
}

/// Hydrated Wi-Fi, Updates, and Developer Options configuration snapshot from `greenlight-daemon`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DevSyncConfigUi {
    pub developer_mode: bool,
    pub auto_download_updates: bool,
    pub auto_upload_logs: bool,
    pub saved_network_count: u8,
    pub configured_ssid: StackStr<48>,
    pub ssh_configured: bool,
    pub trusted_ssh_count: u16,
    pub queued_drives: u8,
    pub ap_ssid: StackStr<32>,
    pub manual_upload_transport: ManualUploadTransport,
}

/// Live parked iPhone QR setup update pushed from `greenlight-daemon`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DevWifiSetupUi {
    pub phase: DevQrPhase,
    pub ap_ssid: StackStr<32>,
    pub url: StackStr<64>,
    pub host_port: StackStr<32>,
    pub saved_ssid: StackStr<48>,
    pub ssh_configured: bool,
    pub error: StackStr<48>,
}

/// Live drive log upload status update pushed from `greenlight-daemon`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DevUploadStatusUi {
    pub state: DevUploadState,
    pub queued_drives: u8,
    pub last_upload_age: StackStr<16>,
    pub detail: StackStr<48>,
}

/// Live Developer SSH status update pushed from `greenlight-daemon`.
///
/// `state` / `ip_addr` reflect the optional parked Home Wi-Fi STA join (which may pause CarPlay
/// AP on single-radio boards), while `reachable_ips`, `auth_window_remaining_s`, and
/// `trusted_ssh_count` reflect standing all-interface Developer Mode SSH across `eth0`, CarPlay AP
/// (`192.168.100.1`), Home STA, and `wlan1`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DevLiveSshUi {
    pub state: DevLiveSshState,
    pub ip_addr: StackStr<24>,
    pub reachable_ips: StackStr<48>,
    pub error: StackStr<48>,
    /// Standing SSH / Authorize Window failure surfaced directly on Row 1 (`DevAuthorizeSsh`).
    pub ssh_auth_error: StackStr<48>,
    pub auth_window_remaining_s: u16,
    pub trusted_ssh_count: Option<u16>,
}

/// Zero-allocation QR setup session sub-state (encoded once when setup URL arrives).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DevQrSessionState {
    pub phase: DevQrPhase,
    pub session_active: bool,
    pub encode_failed: bool,
    pub saved_hold_s: f32,
    pub ap_ssid: StackStr<32>,
    pub host_port: StackStr<32>,
    pub error: StackStr<48>,
    pub matrix: QrMatrix,
}

impl Default for DevQrSessionState {
    fn default() -> Self {
        Self {
            phase: DevQrPhase::Inactive,
            session_active: false,
            encode_failed: false,
            saved_hold_s: 0.0,
            ap_ssid: StackStr::from_str_trunc(DEV_DEFAULT_AP_SSID),
            host_port: StackStr::new(),
            error: StackStr::new(),
            matrix: QrMatrix::empty(),
        }
    }
}

/// Zero-allocation Wi-Fi, Updates, and Developer Options state owned by [`super::super::KodoEngine`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DevSettingsState {
    pub enabled: bool,
    pub auto_download_updates: bool,
    pub auto_upload: bool,
    pub saved_network_count: u8,
    pub ssh_configured: bool,
    pub trusted_ssh_count: u16,
    pub version_tap_count: u8,
    pub version_tap_timer_s: f32,
    pub configured_ssid: StackStr<48>,
    pub queued_drives: u8,
    pub upload_state: DevUploadState,
    pub upload_age: StackStr<16>,
    pub upload_detail: StackStr<48>,
    pub live_ssh_state: DevLiveSshState,
    pub live_ssh_ip: StackStr<24>,
    pub ssh_reachable_ips: StackStr<48>,
    pub live_ssh_error: StackStr<48>,
    /// Standing SSH / Authorize Window failure surfaced directly on Row 1 (`DevAuthorizeSsh`).
    pub ssh_auth_error: StackStr<48>,
    pub ssh_auth_window_s: f32,
    pub manual_upload_transport: ManualUploadTransport,
    pub qr: DevQrSessionState,
}

impl DevSettingsState {
    /// True when at least one saved Internet Wi-Fi network is configured.
    #[inline]
    pub fn is_wifi_configured(&self) -> bool {
        self.saved_network_count > 0 || !self.configured_ssid.is_empty()
    }

    /// True when Home Wi-Fi is configured so parked Home Wi-Fi SSH Debug can connect.
    #[inline]
    pub fn can_enable_live_ssh(&self) -> bool {
        self.is_wifi_configured()
    }

    /// Best display string for reachable SSH IPv4 address(es), preferring all-interface
    /// `ssh_reachable_ips` and falling back to Home Wi-Fi STA `live_ssh_ip`.
    #[inline]
    pub fn primary_ssh_display_ips(&self) -> &str {
        if !self.ssh_reachable_ips.is_empty() {
            self.ssh_reachable_ips.as_str()
        } else {
            self.live_ssh_ip.as_str()
        }
    }

    /// Effective count of trusted SSH keys/CAs for contextual Developer footer copy.
    #[inline]
    pub fn effective_trusted_ssh_count(&self) -> u16 {
        self.trusted_ssh_count.max(u16::from(self.ssh_configured))
    }
}
