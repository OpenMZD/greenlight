// SPDX-License-Identifier: GPL-3.0-or-later
//! HomeLink-style multi-slot Internet Wi-Fi profiles (up to 5 slots), supporting UTF-8 SSIDs
//! rendered as injection-proof hex in `wpa_supplicant.conf`, `AutoOnPark` vs `OnDemandOnly`
//! connect rules, and WPA-PSK / 802.1X EAP-TLS / 802.1X PEAP authentication.

use super::ConfigError;
use super::certs::validate_slot_id;
use crate::crypto::{encode_hex, zeroize_string};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// Maximum number of HomeLink-style Internet Wi-Fi slots persisted on the car.
pub const MAX_SAVED_WIFI_NETWORKS: usize = 5;

/// Built-in default Greenlight telemetry S3-compatible upload base URL.
pub const DEFAULT_TELEMETRY_UPLOAD_URL: &str =
    "https://telemetry.greenlight.harding.dev/v1/upload/";

/// Maximum byte length of an 802.1X EAP identity, password, or key passphrase.
const MAX_EAP_FIELD_BYTES: usize = 128;

/// Maximum byte length of a RADIUS `domain_suffix_match` DNS constraint.
const MAX_DOMAIN_SUFFIX_BYTES: usize = 253;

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

/// Authentication credentials for a [`SavedWifiNetwork`] slot.
///
/// All secret fields (`psk`, `key_passphrase`, `password`) are zeroized on [`Drop`] and redacted
/// in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WifiAuth {
    WpaPsk {
        psk: String,
    },
    EapTls {
        identity: String,
        #[serde(default)]
        ca_cert_path: Option<PathBuf>,
        client_cert_path: PathBuf,
        #[serde(default)]
        private_key_path: Option<PathBuf>,
        #[serde(default)]
        key_passphrase: Option<String>,
        #[serde(default)]
        domain_suffix_match: Option<String>,
    },
    EapPeap {
        identity: String,
        password: String,
        #[serde(default)]
        ca_cert_path: Option<PathBuf>,
        #[serde(default)]
        domain_suffix_match: Option<String>,
    },
}

impl Drop for WifiAuth {
    fn drop(&mut self) {
        match self {
            Self::WpaPsk { psk } => zeroize_string(psk),
            Self::EapTls { key_passphrase, .. } => {
                if let Some(pw) = key_passphrase {
                    zeroize_string(pw);
                }
            }
            Self::EapPeap { password, .. } => zeroize_string(password),
        }
    }
}

impl fmt::Debug for WifiAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WpaPsk { .. } => f
                .debug_struct("WpaPsk")
                .field("psk", &"<redacted>")
                .finish(),
            Self::EapTls {
                identity,
                ca_cert_path,
                client_cert_path,
                private_key_path,
                key_passphrase,
                domain_suffix_match,
            } => f
                .debug_struct("EapTls")
                .field("identity", identity)
                .field("ca_cert_path", ca_cert_path)
                .field("client_cert_path", client_cert_path)
                .field("private_key_path", private_key_path)
                .field(
                    "key_passphrase",
                    &key_passphrase.as_ref().map(|_| "<redacted>"),
                )
                .field("domain_suffix_match", domain_suffix_match)
                .finish(),
            Self::EapPeap {
                identity,
                ca_cert_path,
                domain_suffix_match,
                ..
            } => f
                .debug_struct("EapPeap")
                .field("identity", identity)
                .field("password", &"<redacted>")
                .field("ca_cert_path", ca_cert_path)
                .field("domain_suffix_match", domain_suffix_match)
                .finish(),
        }
    }
}

impl WifiAuth {
    /// Human-readable security mode label shown in the quiet Kodo Companion UI.
    pub fn security_label(&self) -> &'static str {
        match self {
            Self::WpaPsk { .. } => "WPA2 / WPA3",
            Self::EapTls { .. } => "802.1X TLS",
            Self::EapPeap { .. } => "802.1X PEAP",
        }
    }

    /// Short machine-readable auth type tag (`"wpa_psk"`, `"eap_tls"`, `"eap_peap"`).
    pub fn kind_tag(&self) -> &'static str {
        match self {
            Self::WpaPsk { .. } => "wpa_psk",
            Self::EapTls { .. } => "eap_tls",
            Self::EapPeap { .. } => "eap_peap",
        }
    }

    /// Return all certificate/key filesystem paths referenced by this authentication profile.
    pub fn cert_paths(&self) -> Vec<&Path> {
        let mut out = Vec::new();
        match self {
            Self::WpaPsk { .. } => {}
            Self::EapTls {
                ca_cert_path,
                client_cert_path,
                private_key_path,
                ..
            } => {
                if let Some(ca) = ca_cert_path {
                    out.push(ca.as_path());
                }
                out.push(client_cert_path.as_path());
                if let Some(kp) = private_key_path {
                    out.push(kp.as_path());
                }
            }
            Self::EapPeap { ca_cert_path, .. } => {
                if let Some(ca) = ca_cert_path {
                    out.push(ca.as_path());
                }
            }
        }
        out
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        match self {
            Self::WpaPsk { psk } => validate_wpa_psk(psk),
            Self::EapTls {
                identity,
                ca_cert_path,
                client_cert_path,
                private_key_path,
                key_passphrase,
                domain_suffix_match,
            } => {
                validate_wpa_quoted_value("EAP-TLS identity", identity, MAX_EAP_FIELD_BYTES)?;
                validate_cert_path("client_cert_path", client_cert_path)?;
                if let Some(ca) = ca_cert_path {
                    validate_cert_path("ca_cert_path", ca)?;
                }
                if let Some(kp) = private_key_path {
                    validate_cert_path("private_key_path", kp)?;
                    if is_pkcs12_path(client_cert_path) {
                        return Err(ConfigError::InvalidWifi(
                            "EAP-TLS PKCS#12 (.p12/.pfx) bundle cannot be combined with a separate private_key_path"
                                .to_string(),
                        ));
                    }
                } else if !is_pkcs12_path(client_cert_path) {
                    return Err(ConfigError::InvalidWifi(
                        "EAP-TLS client_cert_path without private_key_path must be a .p12 or .pfx bundle"
                            .to_string(),
                    ));
                }
                if let Some(pw) = key_passphrase
                    && !pw.is_empty()
                {
                    validate_wpa_quoted_value("private key passphrase", pw, MAX_EAP_FIELD_BYTES)?;
                }
                if let Some(dom) = domain_suffix_match {
                    if ca_cert_path.is_none() {
                        return Err(ConfigError::InvalidWifi(
                            "domain_suffix_match requires ca_cert_path to verify RADIUS server"
                                .to_string(),
                        ));
                    }
                    validate_domain_suffix(dom)?;
                }
                Ok(())
            }
            Self::EapPeap {
                identity,
                password,
                ca_cert_path,
                domain_suffix_match,
            } => {
                validate_wpa_quoted_value("PEAP identity", identity, MAX_EAP_FIELD_BYTES)?;
                validate_wpa_quoted_value("PEAP password", password, MAX_EAP_FIELD_BYTES)?;
                if let Some(ca) = ca_cert_path {
                    validate_cert_path("ca_cert_path", ca)?;
                }
                if let Some(dom) = domain_suffix_match {
                    if ca_cert_path.is_none() {
                        return Err(ConfigError::InvalidWifi(
                            "domain_suffix_match requires ca_cert_path to verify RADIUS server"
                                .to_string(),
                        ));
                    }
                    validate_domain_suffix(dom)?;
                }
                Ok(())
            }
        }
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
    /// Validate slot ID, UTF-8 SSID (`1..=32` non-control bytes), and auth credentials.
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

    /// Render a hardened `wpa_supplicant.conf` for this network slot using unquoted hex
    /// `ssid=<hex>` so emoji, curly quotes, spaces, and arbitrary UTF-8 SSIDs never inject syntax.
    pub fn render_wpa_supplicant_conf(&self, country_code: &str) -> Result<String, ConfigError> {
        self.validate()?;
        if country_code.len() != 2 || !country_code.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(ConfigError::InvalidWifi(format!(
                "invalid regulatory country_code {country_code:?}"
            )));
        }

        let ssid_hex = self.ssid_hex();
        let mut out = format!(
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
"
        );

        match &self.auth {
            WifiAuth::WpaPsk { psk } => {
                out.push_str("    key_mgmt=WPA-PSK\n");
                let is_hex_pmk = psk.len() == 64 && psk.bytes().all(|b| b.is_ascii_hexdigit());
                if is_hex_pmk {
                    out.push_str(&format!("    psk={psk}\n"));
                } else {
                    out.push_str(&format!("    psk=\"{psk}\"\n"));
                }
            }
            WifiAuth::EapTls {
                identity,
                ca_cert_path,
                client_cert_path,
                private_key_path,
                key_passphrase,
                domain_suffix_match,
            } => {
                out.push_str("    key_mgmt=WPA-EAP\n");
                out.push_str("    eap=TLS\n");
                out.push_str(&format!("    identity=\"{identity}\"\n"));
                if let Some(ca) = ca_cert_path {
                    out.push_str(&format!("    ca_cert=\"{}\"\n", ca.display()));
                }
                if let Some(kp) = private_key_path {
                    out.push_str(&format!(
                        "    client_cert=\"{}\"\n",
                        client_cert_path.display()
                    ));
                    out.push_str(&format!("    private_key=\"{}\"\n", kp.display()));
                } else {
                    // PKCS#12 (.p12/.pfx) bundle: wpa_supplicant loads cert+key via `private_key=`.
                    out.push_str(&format!(
                        "    private_key=\"{}\"\n",
                        client_cert_path.display()
                    ));
                }
                if let Some(pw) = key_passphrase
                    && !pw.is_empty()
                {
                    out.push_str(&format!("    private_key_passwd=\"{pw}\"\n"));
                }
                if let Some(dom) = domain_suffix_match {
                    out.push_str(&format!("    domain_suffix_match=\"{dom}\"\n"));
                }
            }
            WifiAuth::EapPeap {
                identity,
                password,
                ca_cert_path,
                domain_suffix_match,
            } => {
                out.push_str("    key_mgmt=WPA-EAP\n");
                out.push_str("    eap=PEAP\n");
                out.push_str(&format!("    identity=\"{identity}\"\n"));
                out.push_str(&format!("    password=\"{password}\"\n"));
                out.push_str("    phase2=\"auth=MSCHAPV2\"\n");
                if let Some(ca) = ca_cert_path {
                    out.push_str(&format!("    ca_cert=\"{}\"\n", ca.display()));
                }
                if let Some(dom) = domain_suffix_match {
                    out.push_str(&format!("    domain_suffix_match=\"{dom}\"\n"));
                }
            }
        }

        out.push_str("}\n");
        Ok(out)
    }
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

/// Validate a WPA2/WPA3 PSK (`8..=63` printable ASCII without quotes/backslashes, or `64`-hex PMK).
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

fn validate_wpa_quoted_value(label: &str, val: &str, max_len: usize) -> Result<(), ConfigError> {
    if val.is_empty() || val.len() > max_len {
        return Err(ConfigError::InvalidWifi(format!(
            "{label} must be 1..={max_len} bytes"
        )));
    }
    if val
        .bytes()
        .any(|b| !(0x20..=0x7e).contains(&b) || b == b'"' || b == b'\\')
    {
        return Err(ConfigError::InvalidWifi(format!(
            "{label} contains forbidden quotes, backslashes, or control characters"
        )));
    }
    Ok(())
}

fn is_pkcs12_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("p12") || e.eq_ignore_ascii_case("pfx"))
}

fn validate_cert_path(label: &str, path: &Path) -> Result<(), ConfigError> {
    let Some(s) = path.to_str() else {
        return Err(ConfigError::InvalidWifi(format!(
            "{label} path must be valid UTF-8"
        )));
    };
    if s.is_empty()
        || !path.is_absolute()
        || s.contains("..")
        || s.bytes()
            .any(|b| !(0x21..=0x7e).contains(&b) || b == b'"' || b == b'\\')
    {
        return Err(ConfigError::InvalidWifi(format!(
            "{label} path {s:?} must be an absolute non-traversal printable path"
        )));
    }
    Ok(())
}

fn validate_domain_suffix(dom: &str) -> Result<(), ConfigError> {
    if dom.is_empty()
        || dom.len() > MAX_DOMAIN_SUFFIX_BYTES
        || dom.starts_with('.')
        || dom.ends_with('.')
        || dom.contains("..")
    {
        return Err(ConfigError::InvalidWifi(format!(
            "invalid RADIUS domain_suffix_match {dom:?}"
        )));
    }
    for label in dom.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(ConfigError::InvalidWifi(format!(
                "invalid DNS label {label:?} in domain_suffix_match"
            )));
        }
    }
    Ok(())
}
