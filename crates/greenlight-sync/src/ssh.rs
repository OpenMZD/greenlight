// SPDX-License-Identifier: GPL-3.0-or-later
//! Standard OpenSSH `sshd` debug manager for Developer Mode standing all-interface access
//! (`0.0.0.0:22`) and parked Home Wi-Fi STA sessions.
//!
//! Security invariants:
//! - Binds a validated IPv4 `ListenAddress` (`0.0.0.0:22` for all active interfaces in Developer
//!   Mode, or a specific unicast IPv4; rejects broadcast and multicast addresses).
//! - Disables passwords, KbdInteractive, and PAM (`PubkeyAuthentication yes`,
//!   `PermitRootLogin prohibit-password`, optional `TrustedUserCAKeys`).
//! - Requires at least one validated OpenSSH public key or OpenSSH User CA key before starting
//!   unless `allow_interactive_auth` (`AuthorizedKeysCommand`) is enabled.
//! - Generates a pure-Rust Ed25519 OpenSSH private key (`0600`) when no host key exists.
//! - Cleanly stops `sshd` (`SIGTERM` -> bounded wait -> `SIGKILL` + `wait`) and scrubs runtime
//!   config/keys on `stop()` / `stop_standing()` and `Drop`.

use crate::config::{validate_ssh_authorized_key_line, validate_ssh_trusted_ca_key_line};
use crate::crypto::{generate_openssh_ed25519_keypair, zeroize_string};
use crate::wifi::{
    WifiError, WifiPlatform, ensure_secure_dir, remove_wpa_config_secure, write_wpa_config_secure,
};
use std::fmt;
use std::fs;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Default runtime directory for ephemeral `sshd_config`, keys, and pidfile.
pub const DEFAULT_SSH_RUNTIME_DIR: &str = "/run/greenlight/ssh";

/// Default OpenSSH server binary path on Mazda Gen-1 Linux.
pub const DEFAULT_SSHD_BIN: &str = "/usr/sbin/sshd";

/// Default `AuthorizedKeysCommand` helper binary (`greenlight-sync ssh-auth %u %t %k %f`).
pub const DEFAULT_SSH_AUTH_CMD_BIN: &str = "/usr/bin/greenlight-sync";

/// Default SSH listen port.
pub const DEFAULT_SSH_PORT: u16 = 22;

const STOP_GRACE_MS: u64 = 1_500;

/// Errors produced when configuring, spawning, or tearing down Live SSH Debug.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshError {
    InvalidConfig(String),
    Io(String),
    SpawnFailed(String),
    Firewall(WifiError),
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(s) => write!(f, "invalid SSH debug config: {s}"),
            Self::Io(s) => write!(f, "SSH debug I/O error: {s}"),
            Self::SpawnFailed(s) => write!(f, "failed to launch sshd: {s}"),
            Self::Firewall(e) => write!(f, "SSH firewall update failed: {e}"),
        }
    }
}

impl std::error::Error for SshError {}

/// How OpenSSH `AuthorizedKeysCommand` resolves persisted SSH keys when invoked by `sshd`
/// (which scrubs inherited environment variables).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SshAuthLookupMode {
    /// Omit `--state-dir` / `--no-state-dir` so `ssh-auth` falls back to its env / default path.
    #[default]
    DefaultEnv,
    /// Pass explicit `--state-dir <dir>` so `ssh-auth` reads the exact adopted `EvtHello` storage dir.
    StateDir(PathBuf),
    /// Pass `--no-state-dir` so Live-USB Try never reads stale persistent SSH credentials from disk.
    EphemeralNoDisk,
}

/// Optional `AuthorizedKeysCommand` target binary and explicit CLI path flags rendered into `sshd_config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SshAuthCommandConfig<'a> {
    pub bin: &'a Path,
    pub lookup: &'a SshAuthLookupMode,
    pub sock_path: Option<&'a Path>,
}

/// Paths and binary configuration for [`SshDebugManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshDebugConfig {
    pub runtime_dir: PathBuf,
    /// Optional persisted Ed25519 host key path (defaults to ephemeral `<runtime_dir>/ssh_host_ed25519_key`).
    pub host_key_path: PathBuf,
    pub sshd_bin: PathBuf,
    /// Absolute path to `greenlight-sync` / `greenlightd` invoked via OpenSSH `AuthorizedKeysCommand`.
    pub auth_command_bin: PathBuf,
    /// Explicit `--state-dir` / `--no-state-dir` lookup directive passed to `AuthorizedKeysCommand`.
    pub auth_lookup: SshAuthLookupMode,
    /// Optional explicit `--sock <path>` passed to `AuthorizedKeysCommand`.
    pub auth_sock_path: Option<PathBuf>,
    /// Allow launching `sshd` with empty static keys when ADB-style on-screen `AuthorizedKeysCommand`
    /// approval is active (default `true`; set `false` to require static keys/CAs upfront).
    pub allow_interactive_auth: bool,
    pub port: u16,
}

impl Default for SshDebugConfig {
    fn default() -> Self {
        let runtime_dir = PathBuf::from(DEFAULT_SSH_RUNTIME_DIR);
        Self {
            host_key_path: runtime_dir.join("ssh_host_ed25519_key"),
            runtime_dir,
            sshd_bin: PathBuf::from(DEFAULT_SSHD_BIN),
            auth_command_bin: PathBuf::from(DEFAULT_SSH_AUTH_CMD_BIN),
            auth_lookup: SshAuthLookupMode::DefaultEnv,
            auth_sock_path: None,
            allow_interactive_auth: true,
            port: DEFAULT_SSH_PORT,
        }
    }
}

/// Prepared `sshd` runtime files rendered on disk prior to process spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSshFiles {
    pub listen_addr: Ipv4Addr,
    pub port: u16,
    pub host_key_path: PathBuf,
    pub authorized_keys_path: PathBuf,
    pub trusted_ca_keys_path: Option<PathBuf>,
    pub sshd_config_path: PathBuf,
    pub pid_path: PathBuf,
    pub host_key_ephemeral: bool,
}

/// Manages an OpenSSH `sshd` debug process bound to a validated IPv4 listen address
/// (`0.0.0.0` for all-interface Developer Mode SSH or a specific STA IPv4).
pub struct SshDebugManager {
    config: SshDebugConfig,
    child: Option<Child>,
    prepared: Option<PreparedSshFiles>,
    active_iface: Option<String>,
}

impl Drop for SshDebugManager {
    fn drop(&mut self) {
        self.stop_process_and_cleanup();
    }
}

impl SshDebugManager {
    pub fn new(config: SshDebugConfig) -> Self {
        Self {
            config,
            child: None,
            prepared: None,
            active_iface: None,
        }
    }

    pub fn is_running(&mut self) -> bool {
        let Some(ref mut c) = self.child else {
            return false;
        };
        match c.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.child = None;
                false
            }
        }
    }

    pub fn prepared(&self) -> Option<&PreparedSshFiles> {
        self.prepared.as_ref()
    }

    /// Validate `sta_ip` and SSH key/CA credentials, generate or reuse the Ed25519 host key,
    /// and write strict `0600` `authorized_keys`, optional `trusted_user_ca_keys`, and `sshd_config`.
    pub fn prepare_files(
        &self,
        sta_ip: Ipv4Addr,
        authorized_keys: &[String],
        trusted_user_ca_keys: &[String],
    ) -> Result<PreparedSshFiles, SshError> {
        validate_ssh_listen_ip(sta_ip)?;
        if self.config.port == 0 {
            return Err(SshError::InvalidConfig("SSH port must be >= 1".to_string()));
        }
        if authorized_keys.is_empty()
            && trusted_user_ca_keys.is_empty()
            && !self.config.allow_interactive_auth
        {
            return Err(SshError::InvalidConfig(
                "at least one authorized key or trusted user CA key is required".to_string(),
            ));
        }
        for key in authorized_keys {
            validate_ssh_authorized_key_line(key)
                .map_err(|e| SshError::InvalidConfig(e.to_string()))?;
        }
        for ca in trusted_user_ca_keys {
            validate_ssh_trusted_ca_key_line(ca)
                .map_err(|e| SshError::InvalidConfig(e.to_string()))?;
        }

        ensure_secure_dir(&self.config.runtime_dir)
            .map_err(|e| SshError::Io(format!("secure ssh runtime dir: {e}")))?;

        let host_key_ephemeral = self
            .config
            .host_key_path
            .starts_with(&self.config.runtime_dir);
        ensure_ed25519_host_key(&self.config.host_key_path)?;

        let authorized_keys_path = self.config.runtime_dir.join("authorized_keys");
        let auth_content = if authorized_keys.is_empty() {
            String::new()
        } else {
            let mut s = authorized_keys.join("\n");
            s.push('\n');
            s
        };
        write_wpa_config_secure(&authorized_keys_path, &auth_content)
            .map_err(|e| SshError::Io(format!("write authorized_keys: {e}")))?;

        let trusted_ca_keys_path = if trusted_user_ca_keys.is_empty() {
            let stale = self.config.runtime_dir.join("trusted_user_ca_keys");
            let _ = remove_wpa_config_secure(&stale);
            None
        } else {
            let ca_path = self.config.runtime_dir.join("trusted_user_ca_keys");
            let mut ca_content = trusted_user_ca_keys.join("\n");
            ca_content.push('\n');
            write_wpa_config_secure(&ca_path, &ca_content)
                .map_err(|e| SshError::Io(format!("write trusted_user_ca_keys: {e}")))?;
            Some(ca_path)
        };

        let pid_path = self.config.runtime_dir.join("sshd.pid");
        let sshd_config_path = self.config.runtime_dir.join("sshd_config");
        let auth_cmd_opt = self
            .config
            .allow_interactive_auth
            .then_some(SshAuthCommandConfig {
                bin: self.config.auth_command_bin.as_path(),
                lookup: &self.config.auth_lookup,
                sock_path: self.config.auth_sock_path.as_deref(),
            });
        let rendered_conf = render_sshd_config_with_auth(
            sta_ip,
            self.config.port,
            &self.config.host_key_path,
            &authorized_keys_path,
            trusted_ca_keys_path.as_deref(),
            &pid_path,
            auth_cmd_opt,
        )?;
        write_wpa_config_secure(&sshd_config_path, &rendered_conf)
            .map_err(|e| SshError::Io(format!("write sshd_config: {e}")))?;

        Ok(PreparedSshFiles {
            listen_addr: sta_ip,
            port: self.config.port,
            host_key_path: self.config.host_key_path.clone(),
            authorized_keys_path,
            trusted_ca_keys_path,
            sshd_config_path,
            pid_path,
            host_key_ephemeral,
        })
    }

    /// Start OpenSSH `sshd -D -e -f <conf>` bound to `listen_ip` (e.g. `0.0.0.0` for all active
    /// interfaces in Developer Mode) without coupling to a Wi-Fi STA firewall interface.
    pub fn start_standing(
        &mut self,
        listen_ip: Ipv4Addr,
        authorized_keys: &[String],
        trusted_user_ca_keys: &[String],
    ) -> Result<&PreparedSshFiles, SshError> {
        if self.is_running() {
            return Err(SshError::InvalidConfig(
                "SSH debug session is already running".to_string(),
            ));
        }

        let files = self.prepare_files(listen_ip, authorized_keys, trusted_user_ca_keys)?;
        let child = match Command::new(&self.config.sshd_bin)
            .args(["-D", "-e", "-f"])
            .arg(&files.sshd_config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                cleanup_prepared_files(&files);
                return Err(SshError::SpawnFailed(format!(
                    "{}: {e}",
                    self.config.sshd_bin.display()
                )));
            }
        };

        self.child = Some(child);
        self.prepared = Some(files);
        self.active_iface = None;

        Ok(self.prepared.as_ref().expect("prepared files stored"))
    }

    /// Stop a standing `sshd` process (`SIGTERM` -> bounded wait -> `SIGKILL` + reap) and securely
    /// remove runtime config and ephemeral keys.
    pub fn stop_standing(&mut self) {
        self.stop_process_and_cleanup();
    }

    /// Start OpenSSH `sshd -D -e -f <conf>` bound to `sta_ip` and open TCP `port` in
    /// `GREENLIGHT_STA_IN` on `sta_iface` (failing closed and closing TCP `port` on spawn error).
    pub fn start(
        &mut self,
        sta_iface: &str,
        sta_ip: Ipv4Addr,
        authorized_keys: &[String],
        trusted_user_ca_keys: &[String],
        platform: &mut dyn WifiPlatform,
    ) -> Result<&PreparedSshFiles, SshError> {
        let _ = self.start_standing(sta_ip, authorized_keys, trusted_user_ca_keys)?;
        self.active_iface = Some(sta_iface.to_string());

        if let Err(e) = platform.set_ssh_inbound(sta_iface, Some(self.config.port)) {
            self.stop_process_and_cleanup();
            return Err(SshError::Firewall(e));
        }

        Ok(self.prepared.as_ref().expect("prepared files stored"))
    }

    /// Stop `sshd` (`SIGTERM` -> bounded wait -> `SIGKILL` + reap), close the configured SSH TCP
    /// port in `GREENLIGHT_STA_IN`, and securely remove runtime config and keys.
    pub fn stop(&mut self, platform: &mut dyn WifiPlatform) -> Result<(), SshError> {
        let iface = self.active_iface.take();
        self.stop_process_and_cleanup();
        if let Some(ref ifname) = iface {
            platform
                .set_ssh_inbound(ifname, None)
                .map_err(SshError::Firewall)?;
        }
        Ok(())
    }

    fn stop_process_and_cleanup(&mut self) {
        self.active_iface = None;
        if let Some(mut child) = self.child.take() {
            terminate_child_gracefully(&mut child, Duration::from_millis(STOP_GRACE_MS));
        }
        if let Some(files) = self.prepared.take() {
            cleanup_prepared_files(&files);
        }
    }
}

/// Validate that the SSH bind address is a valid IPv4 listen address (`0.0.0.0` for all active
/// interfaces in Developer Mode, or a concrete unicast IPv4; rejects broadcast and multicast).
pub fn validate_ssh_listen_ip(ip: Ipv4Addr) -> Result<(), SshError> {
    if ip.is_broadcast() || ip.is_multicast() {
        return Err(SshError::InvalidConfig(format!(
            "refusing to bind sshd to forbidden address {ip}"
        )));
    }
    Ok(())
}

/// Render a strict, hardened `sshd_config` binding `ListenAddress <sta_ip>:<port>` only,
/// with optional OpenSSH `AuthorizedKeysCommand <bin> ssh-auth %u %t %k %f` for ADB-style approval.
pub fn render_sshd_config(
    sta_ip: Ipv4Addr,
    port: u16,
    host_key_path: &Path,
    authorized_keys_path: &Path,
    trusted_ca_keys_path: Option<&Path>,
    pid_path: &Path,
    auth_command_bin: Option<&Path>,
) -> Result<String, SshError> {
    let default_lookup = SshAuthLookupMode::DefaultEnv;
    let auth_cmd = auth_command_bin.map(|bin| SshAuthCommandConfig {
        bin,
        lookup: &default_lookup,
        sock_path: None,
    });
    render_sshd_config_with_auth(
        sta_ip,
        port,
        host_key_path,
        authorized_keys_path,
        trusted_ca_keys_path,
        pid_path,
        auth_cmd,
    )
}

/// Render a strict, hardened `sshd_config` with explicit `--state-dir` / `--no-state-dir` and
/// `--sock` flags on `AuthorizedKeysCommand` (surviving OpenSSH `sshd` environment scrubbing).
pub fn render_sshd_config_with_auth(
    sta_ip: Ipv4Addr,
    port: u16,
    host_key_path: &Path,
    authorized_keys_path: &Path,
    trusted_ca_keys_path: Option<&Path>,
    pid_path: &Path,
    auth_command: Option<SshAuthCommandConfig<'_>>,
) -> Result<String, SshError> {
    validate_ssh_listen_ip(sta_ip)?;
    if port == 0 {
        return Err(SshError::InvalidConfig("SSH port must be >= 1".to_string()));
    }
    let hk = check_config_path("HostKey", host_key_path)?;
    let ak = check_config_path("AuthorizedKeysFile", authorized_keys_path)?;
    let pid = check_config_path("PidFile", pid_path)?;

    let mut conf = format!(
        "\
Port {port}
AddressFamily inet
ListenAddress {sta_ip}:{port}
HostKey {hk}
PidFile {pid}
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
PubkeyAuthentication yes
AuthorizedKeysFile {ak}
"
    );

    if let Some(ca) = trusted_ca_keys_path {
        let ca_str = check_config_path("TrustedUserCAKeys", ca)?;
        conf.push_str(&format!("TrustedUserCAKeys {ca_str}\n"));
    }

    if let Some(cmd) = auth_command {
        let cmd_str = check_config_path("AuthorizedKeysCommand", cmd.bin)?;
        let mut line = format!("AuthorizedKeysCommand {cmd_str} ssh-auth");
        match cmd.lookup {
            SshAuthLookupMode::DefaultEnv => {}
            SshAuthLookupMode::StateDir(dir) => {
                let dir_str = check_config_path("AuthorizedKeysCommand --state-dir", dir)?;
                line.push_str(&format!(" --state-dir {dir_str}"));
            }
            SshAuthLookupMode::EphemeralNoDisk => {
                line.push_str(" --no-state-dir");
            }
        }
        if let Some(sock) = cmd.sock_path {
            let sock_str = check_config_path("AuthorizedKeysCommand --sock", sock)?;
            line.push_str(&format!(" --sock {sock_str}"));
        }
        line.push_str(" %u %t %k %f\nAuthorizedKeysCommandUser root\n");
        conf.push_str(&line);
    }

    // Note: omit `UsePAM` so embedded OpenSSH builds compiled `--without-pam` start cleanly
    // (PAM-enabled builds default `UsePAM` to `no` when invoked with `-f <custom_conf>`).
    conf.push_str(
        "\
AllowAgentForwarding no
AllowTcpForwarding no
X11Forwarding no
PermitTunnel no
PermitUserEnvironment no
AuthorizedPrincipalsFile none
Subsystem sftp internal-sftp
",
    );
    Ok(conf)
}

fn check_config_path<'a>(label: &str, path: &'a Path) -> Result<&'a str, SshError> {
    let Some(s) = path.to_str() else {
        return Err(SshError::InvalidConfig(format!(
            "{label} path is not valid UTF-8"
        )));
    };
    if s.is_empty() || !path.is_absolute() || s.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(SshError::InvalidConfig(format!(
            "{label} path {s:?} must be an absolute printable non-whitespace path"
        )));
    }
    Ok(s)
}

fn ensure_ed25519_host_key(host_key_path: &Path) -> Result<(), SshError> {
    if let Ok(meta) = fs::symlink_metadata(host_key_path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(SshError::Io(format!(
                "host key {} is not a regular non-symlink file",
                host_key_path.display()
            )));
        }
        if meta.len() > 0 {
            if (meta.permissions().mode() & 0o077) != 0 {
                fs::set_permissions(host_key_path, fs::Permissions::from_mode(0o600)).map_err(
                    |e| {
                        SshError::Io(format!(
                            "tighten host key {} permissions to 0600: {e}",
                            host_key_path.display()
                        ))
                    },
                )?;
            }
            return Ok(());
        }
    }
    let (mut pem, _pub_line) = generate_openssh_ed25519_keypair("greenlight-host")
        .map_err(|e| SshError::Io(format!("generate Ed25519 host key: {e}")))?;
    let res = write_wpa_config_secure(host_key_path, &pem)
        .map_err(|e| SshError::Io(format!("write Ed25519 host key: {e}")));
    zeroize_string(&mut pem);
    res
}

fn terminate_child_gracefully(child: &mut Child, grace: Duration) {
    let pid = child.id() as libc::pid_t;
    if pid > 1 {
        // SAFETY: `pid` is our own live child process owned by `child`.
        let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if start.elapsed() >= grace {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn cleanup_prepared_files(files: &PreparedSshFiles) {
    let _ = remove_wpa_config_secure(&files.sshd_config_path);
    let _ = remove_wpa_config_secure(&files.authorized_keys_path);
    if let Some(ref ca) = files.trusted_ca_keys_path {
        let _ = remove_wpa_config_secure(ca);
    }
    let _ = fs::remove_file(&files.pid_path);
    if files.host_key_ephemeral {
        let _ = remove_wpa_config_secure(&files.host_key_path);
    }
}
