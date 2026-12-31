// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed Layer-2 Developer Sync configuration and atomic `0600` `O_NOFOLLOW` persistence
//! (`<state_dir>/dev-sync.json`), with volatile secret zeroization and Debug redaction.

mod networks;
mod ssh_keys;
mod url;

pub use networks::{
    DEFAULT_TELEMETRY_UPLOAD_URL, MAX_SAVED_WIFI_NETWORKS, SavedWifiNetwork, WifiAuth,
    WifiConnectMode, validate_slot_id, validate_ssid_utf8, validate_wpa_psk,
};
pub use ssh_keys::{
    AUTHORIZED_KEYS_FILENAME, MAX_AUTHORIZED_KEYS_FILE_BYTES, MAX_SSH_KEY_LINE_BYTES,
    append_authorized_key_file, append_authorized_key_in_dir, authorized_keys_path,
    count_authorized_keys_file, count_authorized_keys_in_dir, count_authorized_keys_str,
    has_legacy_ssh_keys_in_dir, migrate_legacy_ssh_keys_in_dir, validate_ssh_authorized_key_line,
};
pub use url::{
    CARPLAY_AP_IP, MAX_BEARER_TOKEN_BYTES, MAX_UPLOAD_URL_BYTES, ParsedUploadUrl,
    UploadPrivacyMode, UploadScheme, UploadUrlPolicy, generate_uuid_v4, is_rfc1918_ipv4,
    is_ssrf_forbidden_ipv4, validate_bearer_token, validate_upload_url,
    validate_upload_url_with_policy, validate_uuid_v4,
};

use crate::crypto::{zeroize_bytes, zeroize_string};
use crate::wifi::{DEFAULT_WLAN_IFACE, HomeWifiProfile, ensure_secure_dir};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Default Guest persistent state directory (`p4` bind-mounted guest slice).
pub const DEFAULT_STATE_DIR: &str = "/var/lib/mzd/guest/greenlight";

/// Filename stored inside `<state_dir>` for developer sync settings and credentials.
pub const DEV_SYNC_CONFIG_FILENAME: &str = "dev-sync.json";

/// Hard upper bound on serialized `dev-sync.json` size (64 KiB).
pub const MAX_DEV_SYNC_CONFIG_BYTES: u64 = 64 * 1024;

/// Canonical slot ID used both when surfacing legacy `wifi_ssid`/`wifi_psk` via
/// [`DevSyncConfig::effective_networks`] and when migrating it via [`DevSyncConfig::migrate_legacy_wifi`].
pub const LEGACY_MIGRATED_SLOT_ID: &str = "slot-1";

static CONFIG_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors produced when validating, loading, or persisting [`DevSyncConfig`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid Wi-Fi config: {0}")]
    InvalidWifi(String),
    #[error("invalid upload URL: {0}")]
    InvalidUploadUrl(String),
    #[error("invalid bearer token: {0}")]
    InvalidBearerToken(String),
    #[error("invalid SSH key: {0}")]
    InvalidSshKey(String),
    #[error("config I/O error: {0}")]
    Io(String),
    #[error("config JSON error: {0}")]
    Json(String),
}

fn default_true() -> bool {
    true
}

/// Persistent Layer-2 Developer Sync & Zero-USB Kodo Companion configuration stored atomically at
/// `0600` in `<state_dir>/dev-sync.json`.
///
/// Preserves backward-compatible deserialization of legacy single-slot `wifi_ssid`/`wifi_psk`
/// configs alongside HomeLink-style multi-slot `saved_networks` (up to 5 WPA2-PSK slots). All
/// secrets are redacted in [`fmt::Debug`] and zeroized on [`Drop`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevSyncConfig {
    #[serde(default)]
    pub developer_mode_enabled: bool,
    #[serde(default)]
    pub auto_upload_on_park: bool,
    #[serde(default = "default_true")]
    pub auto_download_updates: bool,
    #[serde(default = "default_true")]
    pub share_diagnostics: bool,
    #[serde(default)]
    pub upload_privacy_mode: UploadPrivacyMode,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub saved_networks: Vec<SavedWifiNetwork>,
    #[serde(default)]
    pub wifi_ssid: Option<String>,
    #[serde(default)]
    pub wifi_psk: Option<String>,
    #[serde(default)]
    pub upload_url: Option<String>,
    #[serde(default)]
    pub upload_bearer_token: Option<String>,
}

impl Default for DevSyncConfig {
    fn default() -> Self {
        Self {
            developer_mode_enabled: false,
            auto_upload_on_park: false,
            auto_download_updates: true,
            share_diagnostics: true,
            upload_privacy_mode: UploadPrivacyMode::ScrubPublicPii,
            device_id: None,
            saved_networks: Vec::new(),
            wifi_ssid: None,
            wifi_psk: None,
            upload_url: None,
            upload_bearer_token: None,
        }
    }
}

impl Drop for DevSyncConfig {
    fn drop(&mut self) {
        if let Some(ref mut psk) = self.wifi_psk {
            zeroize_string(psk);
        }
        if let Some(ref mut tok) = self.upload_bearer_token {
            zeroize_string(tok);
        }
    }
}

impl fmt::Debug for DevSyncConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevSyncConfig")
            .field("developer_mode_enabled", &self.developer_mode_enabled)
            .field("auto_upload_on_park", &self.auto_upload_on_park)
            .field("auto_download_updates", &self.auto_download_updates)
            .field("share_diagnostics", &self.share_diagnostics)
            .field("upload_privacy_mode", &self.upload_privacy_mode)
            .field("device_id", &self.device_id)
            .field("saved_networks", &self.saved_networks)
            .field("wifi_ssid", &self.wifi_ssid)
            .field("wifi_psk", &self.wifi_psk.as_ref().map(|_| "<redacted>"))
            .field("upload_url", &self.upload_url)
            .field(
                "upload_bearer_token",
                &self.upload_bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl DevSyncConfig {
    /// Validate every configured field fail-closed.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(ref id) = self.device_id {
            validate_uuid_v4(id)?;
        }

        if self.saved_networks.len() > MAX_SAVED_WIFI_NETWORKS {
            return Err(ConfigError::InvalidWifi(format!(
                "too many saved_networks ({} > {MAX_SAVED_WIFI_NETWORKS})",
                self.saved_networks.len()
            )));
        }
        let mut seen_ids = BTreeSet::new();
        for net in &self.saved_networks {
            net.validate()?;
            if !seen_ids.insert(net.id.as_str()) {
                return Err(ConfigError::InvalidWifi(format!(
                    "duplicate saved network id {:?}",
                    net.id
                )));
            }
        }

        match (&self.wifi_ssid, &self.wifi_psk) {
            (Some(ssid), Some(psk)) => {
                let profile = HomeWifiProfile::new(ssid.clone(), psk.clone(), DEFAULT_WLAN_IFACE);
                profile
                    .validate()
                    .map_err(|e| ConfigError::InvalidWifi(e.to_string()))?;
            }
            (None, None) => {}
            (Some(_), None) => {
                return Err(ConfigError::InvalidWifi(
                    "wifi_ssid is set without wifi_psk".to_string(),
                ));
            }
            (None, Some(_)) => {
                return Err(ConfigError::InvalidWifi(
                    "wifi_psk is set without wifi_ssid".to_string(),
                ));
            }
        }

        if let Some(ref url) = self.upload_url {
            validate_upload_url(url)?;
        }

        if let Some(ref token) = self.upload_bearer_token {
            validate_bearer_token(token)?;
        }

        Ok(())
    }

    /// Return all saved networks, synthesizing a backward-compatible `AutoOnPark` slot when only
    /// legacy `wifi_ssid`/`wifi_psk` fields are populated.
    pub fn effective_networks(&self) -> Vec<SavedWifiNetwork> {
        if !self.saved_networks.is_empty() {
            return self.saved_networks.clone();
        }
        if let (Some(ssid), Some(psk)) = (&self.wifi_ssid, &self.wifi_psk) {
            return vec![SavedWifiNetwork {
                id: LEGACY_MIGRATED_SLOT_ID.to_string(),
                ssid: ssid.clone(),
                mode: WifiConnectMode::AutoOnPark,
                auth: WifiAuth::WpaPsk { psk: psk.clone() },
            }];
        }
        Vec::new()
    }

    /// Return ONLY `AutoOnPark` slots (used at ACC-OFF shutdown; NEVER probes `OnDemandOnly` hotspots).
    pub fn networks_for_park_auto(&self) -> Vec<SavedWifiNetwork> {
        self.effective_networks()
            .into_iter()
            .filter(SavedWifiNetwork::is_auto_on_park)
            .collect()
    }

    /// Return ALL saved slots (`AutoOnPark` + `OnDemandOnly`, used for manual `Upload Now`).
    pub fn networks_for_on_demand(&self) -> Vec<SavedWifiNetwork> {
        self.effective_networks()
    }

    /// Match saved networks against visible scanned SSIDs (ordered by scan priority/RSSI).
    /// When `acc_off == true`, `OnDemandOnly` slots are strictly excluded.
    pub fn match_visible_networks(
        &self,
        visible_ssids: &[String],
        acc_off: bool,
    ) -> Vec<SavedWifiNetwork> {
        let eligible = if acc_off {
            self.networks_for_park_auto()
        } else {
            self.networks_for_on_demand()
        };
        let mut matched = Vec::new();
        for vis in visible_ssids {
            if let Some(net) = eligible.iter().find(|n| n.ssid == *vis)
                && !matched.iter().any(|m: &SavedWifiNetwork| m.id == net.id)
            {
                matched.push(net.clone());
            }
        }
        matched
    }

    /// Promote legacy `wifi_ssid`/`wifi_psk` into `saved_networks[0]` if `saved_networks` is empty.
    pub fn migrate_legacy_wifi(&mut self) {
        if self.saved_networks.is_empty()
            && let (Some(ssid), Some(psk)) = (self.wifi_ssid.take(), self.wifi_psk.take())
        {
            self.saved_networks.push(SavedWifiNetwork {
                id: LEGACY_MIGRATED_SLOT_ID.to_string(),
                ssid,
                mode: WifiConnectMode::AutoOnPark,
                auth: WifiAuth::WpaPsk { psk },
            });
        }
    }

    /// Insert or update a [`SavedWifiNetwork`] slot (enforcing the 5-slot cap).
    pub fn upsert_network(&mut self, net: SavedWifiNetwork) -> Result<(), ConfigError> {
        net.validate()?;
        self.migrate_legacy_wifi();
        if let Some(existing) = self.saved_networks.iter_mut().find(|n| n.id == net.id) {
            *existing = net;
            return Ok(());
        }
        if self.saved_networks.len() >= MAX_SAVED_WIFI_NETWORKS {
            return Err(ConfigError::InvalidWifi(format!(
                "maximum of {MAX_SAVED_WIFI_NETWORKS} saved Wi-Fi networks reached"
            )));
        }
        self.saved_networks.push(net);
        Ok(())
    }

    /// Remove a saved network slot by `id` in memory only (no filesystem mutation).
    pub fn remove_network(&mut self, slot_id: &str) -> Result<bool, ConfigError> {
        validate_slot_id(slot_id)?;
        self.migrate_legacy_wifi();
        let before = self.saved_networks.len();
        self.saved_networks.retain(|n| n.id != slot_id);
        Ok(self.saved_networks.len() < before)
    }

    /// Atomically remove a saved network slot by `id` and persist `<state_dir>/dev-sync.json`
    /// when `state_dir` is `Some`.
    pub fn remove_network_in_dir(
        &mut self,
        slot_id: &str,
        state_dir: Option<&Path>,
    ) -> Result<bool, ConfigError> {
        let mut next = self.clone();
        if !next.remove_network(slot_id)? {
            return Ok(false);
        }
        if let Some(dir) = state_dir {
            next.save_to_dir(dir)?;
        }
        *self = next;
        Ok(true)
    }

    /// Return the effective upload base URL (custom override or built-in Greenlight default).
    pub fn effective_upload_url(&self) -> &str {
        self.upload_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_TELEMETRY_UPLOAD_URL)
    }

    /// True if on-car public-upload PII scrubbing is enabled (default `true`).
    pub fn scrub_public_uploads(&self) -> bool {
        self.upload_privacy_mode.is_scrubbed()
    }

    /// Set whether public uploads apply on-car PII scrubbing.
    pub fn set_scrub_public_uploads(&mut self, enabled: bool) {
        self.upload_privacy_mode = if enabled {
            UploadPrivacyMode::ScrubPublicPii
        } else {
            UploadPrivacyMode::FullLocalDebug
        };
    }

    /// True if a non-default custom upload endpoint URL is configured.
    pub fn is_custom_upload_url(&self) -> bool {
        self.upload_url
            .as_deref()
            .is_some_and(|u| !is_default_telemetry_url(u))
    }

    /// Ensure an anonymous persistent UUIDv4 `device_id` exists, generating one via OS CSPRNG if absent.
    pub fn ensure_device_id(&mut self) -> Result<&str, ConfigError> {
        if self.device_id.is_none() {
            self.device_id = Some(generate_uuid_v4()?);
        }
        Ok(self.device_id.as_deref().expect("device_id populated"))
    }

    /// Rotate the anonymous persistent `device_id` to a fresh OS CSPRNG UUIDv4.
    pub fn reset_device_id(&mut self) -> Result<String, ConfigError> {
        let fresh = generate_uuid_v4()?;
        self.device_id = Some(fresh.clone());
        Ok(fresh)
    }

    /// Build a validated [`HomeWifiProfile`] targeting `iface` when Wi-Fi credentials are set.
    pub fn to_wifi_profile(&self, iface: &str) -> Result<Option<HomeWifiProfile>, ConfigError> {
        if let (Some(ssid), Some(psk)) = (&self.wifi_ssid, &self.wifi_psk) {
            let profile = HomeWifiProfile::new(ssid.clone(), psk.clone(), iface);
            profile
                .validate()
                .map_err(|e| ConfigError::InvalidWifi(e.to_string()))?;
            return Ok(Some(profile));
        }
        if self.wifi_ssid.is_some() || self.wifi_psk.is_some() {
            return Err(ConfigError::InvalidWifi(
                "incomplete Wi-Fi credentials".to_string(),
            ));
        }
        if let Some(net) = self.saved_networks.first() {
            let WifiAuth::WpaPsk { psk } = &net.auth;
            let profile = HomeWifiProfile::new(net.ssid.clone(), psk.clone(), iface);
            profile
                .validate()
                .map_err(|e| ConfigError::InvalidWifi(e.to_string()))?;
            return Ok(Some(profile));
        }
        Ok(None)
    }

    /// Return the explicit RFC1918 `(ip, port)` firewall allow-target if `upload_url` uses LAN HTTP.
    pub fn lan_upload_firewall_target(&self) -> Result<Option<(Ipv4Addr, u16)>, ConfigError> {
        match &self.upload_url {
            Some(url) => Ok(validate_upload_url(url)?.lan_firewall_target()),
            None => Ok(None),
        }
    }

    /// Zeroize and clear all saved Wi-Fi slots, legacy Wi-Fi credentials, and upload URL/token.
    /// Leaves native `<state_dir>/authorized_keys` untouched.
    pub fn forget_wifi(&mut self) {
        if let Some(ref mut psk) = self.wifi_psk {
            zeroize_string(psk);
        }
        if let Some(ref mut tok) = self.upload_bearer_token {
            zeroize_string(tok);
        }
        self.saved_networks.clear();
        self.wifi_ssid = None;
        self.wifi_psk = None;
        self.upload_url = None;
        self.upload_bearer_token = None;
    }

    /// Zeroize and clear saved Wi-Fi credentials and persist `<state_dir>/dev-sync.json`
    /// atomically. Leaves native `<state_dir>/authorized_keys` untouched.
    pub fn forget_wifi_in_dir(&mut self, state_dir: &Path) -> Result<(), ConfigError> {
        let mut cleared = self.clone();
        cleared.forget_wifi();
        cleared.save_to_dir(state_dir)?;
        *self = cleared;
        Ok(())
    }

    /// Load and validate `<state_dir>/dev-sync.json` via `O_NOFOLLOW | O_CLOEXEC`.
    /// Returns `Ok(None)` when the config file does not exist yet.
    pub fn load_from_dir(state_dir: &Path) -> Result<Option<Self>, ConfigError> {
        let path = config_path(state_dir);
        let f = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(ConfigError::Io(format!("open {}: {e}", path.display()))),
        };
        let meta = f
            .metadata()
            .map_err(|e| ConfigError::Io(format!("stat {}: {e}", path.display())))?;
        if !meta.file_type().is_file() {
            return Err(ConfigError::Io(format!(
                "{} is not a regular file",
                path.display()
            )));
        }

        let mut raw = Vec::new();
        f.take(MAX_DEV_SYNC_CONFIG_BYTES.saturating_add(1))
            .read_to_end(&mut raw)
            .map_err(|e| ConfigError::Io(format!("read {}: {e}", path.display())))?;
        if raw.len() as u64 > MAX_DEV_SYNC_CONFIG_BYTES {
            zeroize_bytes(&mut raw);
            return Err(ConfigError::Io(format!(
                "{} exceeds {} byte limit",
                path.display(),
                MAX_DEV_SYNC_CONFIG_BYTES
            )));
        }

        let parse_res: Result<Self, _> = serde_json::from_slice(&raw);
        zeroize_bytes(&mut raw);
        let cfg = parse_res.map_err(|e| ConfigError::Json(e.to_string()))?;
        cfg.validate()?;
        Ok(Some(cfg))
    }

    /// Validate and atomically persist `<state_dir>/dev-sync.json` with `0600` permissions,
    /// `O_NOFOLLOW`, `fsync(file)`, `rename`, and `fsync(state_dir)`.
    ///
    /// If the existing `dev-sync.json` on disk still contains legacy `ssh_authorized_keys` /
    /// `ssh_trusted_user_ca_keys` arrays, they are transparently migrated to
    /// `<state_dir>/authorized_keys` (`0600`) strictly BEFORE replacing `dev-sync.json`.
    pub fn save_to_dir(&self, state_dir: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        ensure_secure_dir(state_dir)
            .map_err(|e| ConfigError::Io(format!("secure state dir: {e}")))?;
        let _ = ssh_keys::migrate_legacy_ssh_keys_to_file_only(state_dir)?;
        self.save_to_dir_inner(state_dir)
    }

    pub(super) fn save_to_dir_inner(&self, state_dir: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        ensure_secure_dir(state_dir)
            .map_err(|e| ConfigError::Io(format!("secure state dir: {e}")))?;

        let mut json =
            serde_json::to_string_pretty(self).map_err(|e| ConfigError::Json(e.to_string()))?;
        json.push('\n');

        let seq = CONFIG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            ".{DEV_SYNC_CONFIG_FILENAME}.tmp.{}.{seq}",
            std::process::id()
        );
        let tmp_path = state_dir.join(&tmp_name);
        let dst_path = config_path(state_dir);

        let write_res = write_atomic_0600(&tmp_path, &dst_path, state_dir, json.as_bytes());
        zeroize_string(&mut json);
        write_res
    }
}

pub(super) fn write_atomic_0600(
    tmp_path: &Path,
    dst_path: &Path,
    parent_dir: &Path,
    bytes: &[u8],
) -> Result<(), ConfigError> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(tmp_path)
        .map_err(|e| ConfigError::Io(format!("create {}: {e}", tmp_path.display())))?;

    let write_step = (|| -> io::Result<()> {
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.flush()?;
        sync_file_strict(&f)?;
        Ok(())
    })();
    if let Err(e) = write_step {
        drop(f);
        let _ = fs::remove_file(tmp_path);
        return Err(ConfigError::Io(format!(
            "write {}: {e}",
            tmp_path.display()
        )));
    }
    drop(f);

    if let Err(e) = fs::rename(tmp_path, dst_path) {
        let _ = fs::remove_file(tmp_path);
        return Err(ConfigError::Io(format!(
            "rename {} -> {}: {e}",
            tmp_path.display(),
            dst_path.display()
        )));
    }
    if let Ok(dir_fd) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(parent_dir)
    {
        let _ = sync_file_strict(&dir_fd);
    }
    Ok(())
}

fn sync_file_strict(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if is_fullfsync_unsupported(&e) => loop {
            // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
            let rc = unsafe { libc::fsync(file.as_raw_fd()) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        },
        Err(e) => Err(e),
    }
}

#[allow(unreachable_patterns)]
fn is_fullfsync_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::ENOTSUP) | Some(libc::EOPNOTSUPP)
    )
}

/// Return `true` when `raw` is blank or normalizes to [`DEFAULT_TELEMETRY_UPLOAD_URL`]
/// (ignoring host case, explicit `:443`, and trailing slash differences).
pub fn is_default_telemetry_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let Ok(default_parsed) = validate_upload_url(DEFAULT_TELEMETRY_UPLOAD_URL) else {
        return trimmed.eq_ignore_ascii_case(DEFAULT_TELEMETRY_UPLOAD_URL);
    };
    let Ok(cand) = validate_upload_url(trimmed) else {
        return false;
    };
    cand.scheme == default_parsed.scheme
        && cand.host == default_parsed.host
        && cand.port == default_parsed.port
        && cand.path.trim_end_matches('/') == default_parsed.path.trim_end_matches('/')
}

pub fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join(DEV_SYNC_CONFIG_FILENAME)
}
