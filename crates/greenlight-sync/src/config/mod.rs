// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed Layer-2 Developer Sync configuration and atomic `0600` `O_NOFOLLOW` persistence
//! (`<state_dir>/dev-sync.json`), with volatile secret zeroization and Debug redaction.

mod ssh_keys;
mod url;

pub use ssh_keys::{
    MAX_SSH_AUTHORIZED_KEYS, MAX_SSH_KEY_LINE_BYTES, MAX_SSH_TRUSTED_CA_KEYS,
    validate_ssh_authorized_key_line, validate_ssh_trusted_ca_key_line,
};
pub use url::{
    CARPLAY_AP_IP, MAX_BEARER_TOKEN_BYTES, MAX_UPLOAD_URL_BYTES, ParsedUploadUrl, UploadScheme,
    UploadUrlPolicy, is_rfc1918_ipv4, is_ssrf_forbidden_ipv4, validate_bearer_token,
    validate_upload_url, validate_upload_url_with_policy,
};

use crate::crypto::{zeroize_bytes, zeroize_string};
use crate::wifi::{DEFAULT_WLAN_IFACE, HomeWifiProfile, ensure_secure_dir};
use serde::{Deserialize, Serialize};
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

static CONFIG_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors produced when validating, loading, or persisting [`DevSyncConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    InvalidWifi(String),
    InvalidUploadUrl(String),
    InvalidBearerToken(String),
    InvalidSshKey(String),
    Io(String),
    Json(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWifi(s) => write!(f, "invalid Wi-Fi config: {s}"),
            Self::InvalidUploadUrl(s) => write!(f, "invalid upload URL: {s}"),
            Self::InvalidBearerToken(s) => write!(f, "invalid bearer token: {s}"),
            Self::InvalidSshKey(s) => write!(f, "invalid SSH key: {s}"),
            Self::Io(s) => write!(f, "config I/O error: {s}"),
            Self::Json(s) => write!(f, "config JSON error: {s}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Persistent Layer-2 Developer Sync configuration stored atomically at `0600` in
/// `<state_dir>/dev-sync.json`.
///
/// Both `wifi_psk` and `upload_bearer_token` are redacted in [`fmt::Debug`] and zeroized in RAM
/// on [`Drop`].
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevSyncConfig {
    #[serde(default)]
    pub developer_mode_enabled: bool,
    #[serde(default)]
    pub auto_upload_on_park: bool,
    #[serde(default)]
    pub wifi_ssid: Option<String>,
    #[serde(default)]
    pub wifi_psk: Option<String>,
    #[serde(default)]
    pub upload_url: Option<String>,
    #[serde(default)]
    pub upload_bearer_token: Option<String>,
    #[serde(default)]
    pub ssh_authorized_keys: Vec<String>,
    #[serde(default)]
    pub ssh_trusted_user_ca_keys: Vec<String>,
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
            .field("wifi_ssid", &self.wifi_ssid)
            .field("wifi_psk", &self.wifi_psk.as_ref().map(|_| "<redacted>"))
            .field("upload_url", &self.upload_url)
            .field(
                "upload_bearer_token",
                &self.upload_bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("ssh_authorized_keys_count", &self.ssh_authorized_keys.len())
            .field(
                "ssh_trusted_user_ca_keys_count",
                &self.ssh_trusted_user_ca_keys.len(),
            )
            .finish()
    }
}

impl DevSyncConfig {
    /// Validate every configured field fail-closed.
    pub fn validate(&self) -> Result<(), ConfigError> {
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

        if self.ssh_authorized_keys.len() > MAX_SSH_AUTHORIZED_KEYS {
            return Err(ConfigError::InvalidSshKey(format!(
                "too many ssh_authorized_keys ({} > {MAX_SSH_AUTHORIZED_KEYS})",
                self.ssh_authorized_keys.len()
            )));
        }
        for key in &self.ssh_authorized_keys {
            validate_ssh_authorized_key_line(key)?;
        }

        if self.ssh_trusted_user_ca_keys.len() > MAX_SSH_TRUSTED_CA_KEYS {
            return Err(ConfigError::InvalidSshKey(format!(
                "too many ssh_trusted_user_ca_keys ({} > {MAX_SSH_TRUSTED_CA_KEYS})",
                self.ssh_trusted_user_ca_keys.len()
            )));
        }
        for ca in &self.ssh_trusted_user_ca_keys {
            validate_ssh_trusted_ca_key_line(ca)?;
        }

        Ok(())
    }

    /// Build a validated [`HomeWifiProfile`] targeting `iface` when Wi-Fi credentials are set.
    pub fn to_wifi_profile(&self, iface: &str) -> Result<Option<HomeWifiProfile>, ConfigError> {
        let (Some(ssid), Some(psk)) = (&self.wifi_ssid, &self.wifi_psk) else {
            if self.wifi_ssid.is_some() || self.wifi_psk.is_some() {
                return Err(ConfigError::InvalidWifi(
                    "incomplete Wi-Fi credentials".to_string(),
                ));
            }
            return Ok(None);
        };
        let profile = HomeWifiProfile::new(ssid.clone(), psk.clone(), iface);
        profile
            .validate()
            .map_err(|e| ConfigError::InvalidWifi(e.to_string()))?;
        Ok(Some(profile))
    }

    /// Return the explicit RFC1918 `(ip, port)` firewall allow-target if `upload_url` uses LAN HTTP.
    pub fn lan_upload_firewall_target(&self) -> Result<Option<(Ipv4Addr, u16)>, ConfigError> {
        match &self.upload_url {
            Some(url) => Ok(validate_upload_url(url)?.lan_firewall_target()),
            None => Ok(None),
        }
    }

    /// True if at least one SSH authorized key or OpenSSH User CA key is configured.
    pub fn has_ssh_credentials(&self) -> bool {
        !self.ssh_authorized_keys.is_empty() || !self.ssh_trusted_user_ca_keys.is_empty()
    }

    /// Zeroize and clear Wi-Fi credentials, upload URL/token, and all SSH keys in memory.
    pub fn forget_wifi_and_ssh(&mut self) {
        if let Some(ref mut psk) = self.wifi_psk {
            zeroize_string(psk);
        }
        if let Some(ref mut tok) = self.upload_bearer_token {
            zeroize_string(tok);
        }
        self.wifi_ssid = None;
        self.wifi_psk = None;
        self.upload_url = None;
        self.upload_bearer_token = None;
        self.ssh_authorized_keys.clear();
        self.ssh_trusted_user_ca_keys.clear();
    }

    /// Zeroize and clear credentials in memory and atomically persist the cleaned config to `state_dir`.
    pub fn forget_wifi_and_ssh_in_dir(&mut self, state_dir: &Path) -> Result<(), ConfigError> {
        self.forget_wifi_and_ssh();
        self.save_to_dir(state_dir)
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
    pub fn save_to_dir(&self, state_dir: &Path) -> Result<(), ConfigError> {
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

pub fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join(DEV_SYNC_CONFIG_FILENAME)
}

fn write_atomic_0600(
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
