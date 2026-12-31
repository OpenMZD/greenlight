// SPDX-License-Identifier: GPL-3.0-or-later
//! HomeLink-style multi-slot Internet Wi-Fi profiles (up to 5 slots), supporting UTF-8 SSIDs
//! rendered as injection-proof hex in `wpa_supplicant.conf`, `AutoOnPark` vs `OnDemandOnly`
//! connect rules, and 2.4 GHz WPA2-PSK passphrase authentication.

use super::ConfigError;
use crate::crypto::{encode_hex, zeroize_string};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Maximum number of HomeLink-style Internet Wi-Fi slots persisted on the car.
pub const MAX_SAVED_WIFI_NETWORKS: usize = 5;

/// Built-in default Greenlight telemetry S3-compatible upload base URL.
pub const DEFAULT_TELEMETRY_UPLOAD_URL: &str =
    "https://telemetry.greenlight.harding.dev/v1/upload/";

/// Connection policy controlling when a saved Internet Wi-Fi slot may be used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiConnectMode {
    /// Home / Work / Cabin networks: eligible automatically on ACC-OFF Park AND on demand.
    #[default]
    AutoOnPark,
    /// Phone Personal Hotspots: NEVER probed at ACC-OFF shutdown; eligible ONLY on explicit demand.
    OnDemandOnly,
}

/// WPA2-PSK authentication credentials for a [`SavedWifiNetwork`] slot.
///
/// The `psk` field is zeroized on [`Drop`] and redacted in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WifiAuth {
    WpaPsk { psk: String },
}

impl Drop for WifiAuth {
    fn drop(&mut self) {
        let Self::WpaPsk { psk } = self;
        zeroize_string(psk);
    }
}

impl fmt::Debug for WifiAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WpaPsk")
            .field("psk", &"<redacted>")
            .finish()
    }
}

impl WifiAuth {
    /// Human-readable security mode label shown in the quiet Kodo Companion UI.
    pub fn security_label(&self) -> &'static str {
        "WPA2-PSK"
    }

    /// Short machine-readable auth type tag (`"wpa_psk"`).
    pub fn kind_tag(&self) -> &'static str {
        "wpa_psk"
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let Self::WpaPsk { psk } = self;
        validate_wpa_psk(psk)
    }
}

/// A single HomeLink-style saved Internet Wi-Fi network slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWifiNetwork {
    pub id: String,
    pub ssid: String,
    #[serde(default)]
    pub mode: WifiConnectMode,
    pub auth: WifiAuth,
}

impl SavedWifiNetwork {
    /// Validate slot ID, UTF-8 SSID (`1..=32` non-control bytes), and WPA2-PSK credentials.
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_slot_id(&self.id)?;
        validate_ssid_utf8(&self.ssid)?;
        self.auth.validate()
    }

    /// Encode the raw UTF-8 SSID bytes as lowercase hex for injection-proof `ssid=<hex>`.
    pub fn ssid_hex(&self) -> String {
        encode_hex(self.ssid.as_bytes())
    }

    /// True if this slot may be probed automatically on ACC-OFF Park.
    pub fn is_auto_on_park(&self) -> bool {
        self.mode == WifiConnectMode::AutoOnPark
    }

    /// Render a hardened WPA2-AES (`RSN`/`CCMP`/`WPA-PSK`) `wpa_supplicant.conf` for this slot
    /// using unquoted hex `ssid=<hex>` so emoji, curly quotes, spaces, and arbitrary UTF-8 SSIDs
    /// never inject syntax.
    pub fn render_wpa_supplicant_conf(&self, country_code: &str) -> Result<String, ConfigError> {
        self.validate()?;
        if country_code.len() != 2 || !country_code.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(ConfigError::InvalidWifi(format!(
                "invalid regulatory country_code {country_code:?}"
            )));
        }

        let WifiAuth::WpaPsk { psk } = &self.auth;
        let ssid_hex = self.ssid_hex();
        let is_hex_pmk = psk.len() == 64 && psk.bytes().all(|b| b.is_ascii_hexdigit());
        let psk_line = if is_hex_pmk {
            format!("    psk={psk}")
        } else {
            format!("    psk=\"{psk}\"")
        };
        Ok(format!(
            "\
update_config=0
country={country_code}
ap_scan=1

network={{
    ssid={ssid_hex}
    scan_ssid=1
    proto=RSN
    pairwise=CCMP
    group=CCMP
    key_mgmt=WPA-PSK
{psk_line}
}}
"
        ))
    }
}

/// Validate a saved Wi-Fi slot identifier (`1..=32` ASCII `[a-zA-Z0-9_-]`).
pub fn validate_slot_id(slot_id: &str) -> Result<(), ConfigError> {
    if slot_id.is_empty()
        || slot_id.len() > 32
        || !slot_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConfigError::InvalidWifi(format!(
            "invalid network slot id {slot_id:?} (must be 1..=32 ASCII [A-Za-z0-9_-])"
        )));
    }
    Ok(())
}

/// Validate a UTF-8 SSID (`1..=32` bytes, zero NUL or ASCII control chars `0x00..=0x1f`, `0x7f`).
///
/// Permits emoji (e.g. `🍂`), curly apostrophes (`Alexander’s iPhone`), accented UTF-8, and
/// printable punctuation because `wpa_supplicant.conf` renders all SSIDs as unquoted hex.
pub fn validate_ssid_utf8(ssid: &str) -> Result<(), ConfigError> {
    let bytes = ssid.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return Err(ConfigError::InvalidWifi(
            "SSID must be 1..=32 UTF-8 bytes".to_string(),
        ));
    }
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err(ConfigError::InvalidWifi(
            "SSID must not contain NUL or ASCII control characters".to_string(),
        ));
    }
    Ok(())
}

/// Validate a WPA2-PSK passphrase (`8..=63` printable ASCII without quotes/backslashes, or `64`-hex PMK).
pub fn validate_wpa_psk(psk: &str) -> Result<(), ConfigError> {
    let is_hex_pmk = psk.len() == 64 && psk.bytes().all(|b| b.is_ascii_hexdigit());
    let is_passphrase = (8..=63).contains(&psk.len())
        && psk
            .bytes()
            .all(|b| (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\');
    if !is_hex_pmk && !is_passphrase {
        return Err(ConfigError::InvalidWifi(
            "PSK must be an 8..=63 char printable ASCII (no quotes/backslashes) passphrase or 64-hex PMK"
                .to_string(),
        ));
    }
    Ok(())
}
