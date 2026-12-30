// SPDX-License-Identifier: GPL-3.0-or-later
//! Standard OpenSSH `sshd` debug manager for Developer Mode standing all-interface access
//! (`0.0.0.0:22`) and parked Home Wi-Fi STA sessions.
//!
//! Security invariants:
//! - Binds a validated IPv4 `ListenAddress` (`0.0.0.0:22` for all active interfaces in Developer
//!   Mode, or a specific unicast IPv4; rejects broadcast and multicast addresses).
//! - Disables passwords, KbdInteractive, and PAM (`PubkeyAuthentication yes`,
//!   `PermitRootLogin prohibit-password`, native `AuthorizedKeysFile`).
//! - Points `AuthorizedKeysFile` directly at persisted `<state_dir>/authorized_keys` on installed
//!   boots (or an ephemeral `0600` `<runtime_dir>/authorized_keys` on Live-USB Try) so OpenSSH
//!   natively evaluates plain keys, `cert-authority,principals="..."`, custom options, and comments.
//! - Generates a pure-Rust Ed25519 OpenSSH private key (`0600`) when no host key exists.
//! - Cleanly stops `sshd` (`SIGTERM` -> bounded wait -> `SIGKILL` + `wait`) and scrubs only
//!   ephemeral runtime files inside `runtime_dir` on `stop()` / `stop_standing()` and `Drop`.

use crate::config::{count_authorized_keys_file, validate_ssh_authorized_key_line};
pub use crate::crypto::host_certificate_path;
use crate::crypto::{
    generate_openssh_ed25519_keypair, validate_openssh_host_cert_file, zeroize_string,
};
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

/// Optional `AuthorizedKeysCommand` target binary and explicit `--sock` flag rendered into `sshd_config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SshAuthCommandConfig<'a> {
    pub bin: &'a Path,
    pub sock_path: Option<&'a Path>,
}

/// Paths and binary configuration for [`SshDebugManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshDebugConfig {
    pub runtime_dir: PathBuf,
    /// Ed25519 host key path (persisted `<state_dir>/ssh_host_ed25519_key` or ephemeral in `runtime_dir`).
    pub host_key_path: PathBuf,
    /// Native OpenSSH `AuthorizedKeysFile` path:
    /// - `None` (default): ephemeral `0600` `<runtime_dir>/authorized_keys` (scrubbed on stop).
    /// - `Some(path)` inside `runtime_dir`: ephemeral `0600` file (scrubbed on stop).
    /// - `Some(path)` outside `runtime_dir` (e.g. `<state_dir>/authorized_keys`): persistent file
    ///   (preserved across restarts; never overwritten or deleted on stop).
    pub authorized_keys_path: Option<PathBuf>,
    pub sshd_bin: PathBuf,
    /// Absolute path to `greenlight-sync` / `greenlightd` invoked via OpenSSH `AuthorizedKeysCommand`.
    pub auth_command_bin: PathBuf,
    /// Optional explicit `--sock <path>` passed to `AuthorizedKeysCommand`.
    pub auth_sock_path: Option<PathBuf>,
    /// Allow launching `sshd` with empty static keys when ADB-style on-screen `AuthorizedKeysCommand`
    /// approval is active (default `true`; set `false` to require static keys upfront).
    pub allow_interactive_auth: bool,
    pub port: u16,
}

impl Default for SshDebugConfig {
    fn default() -> Self {
        let runtime_dir = PathBuf::from(DEFAULT_SSH_RUNTIME_DIR);
        Self {
            host_key_path: runtime_dir.join("ssh_host_ed25519_key"),
            authorized_keys_path: None,
            runtime_dir,
            sshd_bin: PathBuf::from(DEFAULT_SSHD_BIN),
            auth_command_bin: PathBuf::from(DEFAULT_SSH_AUTH_CMD_BIN),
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
    pub host_cert_path: Option<PathBuf>,
    pub authorized_keys_path: PathBuf,
    pub sshd_config_path: PathBuf,
    pub pid_path: PathBuf,
    pub host_key_ephemeral: bool,
    pub authorized_keys_ephemeral: bool,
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

    /// Validate `sta_ip`, generate or reuse the Ed25519 host key, prepare ephemeral
    /// `<runtime_dir>/authorized_keys` (or verify persisted `<state_dir>/authorized_keys` without
    /// overwriting it), and write strict `0600` `sshd_config`.
    pub fn prepare_files(
        &self,
        sta_ip: Ipv4Addr,
        seed_authorized_keys: &[String],
    ) -> Result<PreparedSshFiles, SshError> {
        validate_ssh_listen_ip(sta_ip)?;
        if self.config.port == 0 {
            return Err(SshError::InvalidConfig("SSH port must be >= 1".to_string()));
        }
        for key in seed_authorized_keys {
            validate_ssh_authorized_key_line(key)
                .map_err(|e| SshError::InvalidConfig(e.to_string()))?;
        }

        ensure_secure_dir(&self.config.runtime_dir)
            .map_err(|e| SshError::Io(format!("secure ssh runtime dir: {e}")))?;

        let host_key_ephemeral = self
            .config
            .host_key_path
            .starts_with(&self.config.runtime_dir);
        ensure_ed25519_host_key(&self.config.host_key_path)?;
        // Optional CA-signed host certificate (`<host_key_path>-cert.pub`) on installed boots only;
        // strictly never read on ephemeral / Live-USB Try boots.
        let host_cert_path = (!host_key_ephemeral)
            .then(|| detect_optional_host_certificate(&self.config.host_key_path))
            .flatten();

        let authorized_keys_path = self
            .config
            .authorized_keys_path
            .clone()
            .unwrap_or_else(|| self.config.runtime_dir.join("authorized_keys"));
        let authorized_keys_ephemeral = authorized_keys_path.starts_with(&self.config.runtime_dir);
        if authorized_keys_ephemeral {
            if seed_authorized_keys.is_empty() && !self.config.allow_interactive_auth {
                return Err(SshError::InvalidConfig(
                    "at least one authorized key or cert-authority line is required".to_string(),
                ));
            }
            let auth_content = if seed_authorized_keys.is_empty() {
                String::new()
            } else {
                let mut s = seed_authorized_keys.join("\n");
                s.push('\n');
                s
            };
            write_wpa_config_secure(&authorized_keys_path, &auth_content)
                .map_err(|e| SshError::Io(format!("write authorized_keys: {e}")))?;
        } else {
            verify_persistent_authorized_keys(
                &authorized_keys_path,
                self.config.allow_interactive_auth,
            )?;
        }

        let pid_path = self.config.runtime_dir.join("sshd.pid");
        let sshd_config_path = self.config.runtime_dir.join("sshd_config");
        let auth_cmd_opt = self
            .config
            .allow_interactive_auth
            .then_some(SshAuthCommandConfig {
                bin: self.config.auth_command_bin.as_path(),
                sock_path: self.config.auth_sock_path.as_deref(),
            });
        let rendered_conf = render_sshd_config_with_auth(
            sta_ip,
            self.config.port,
            &self.config.host_key_path,
            host_cert_path.as_deref(),
            &authorized_keys_path,
            &pid_path,
            auth_cmd_opt,
        )?;
        write_wpa_config_secure(&sshd_config_path, &rendered_conf)
            .map_err(|e| SshError::Io(format!("write sshd_config: {e}")))?;

        Ok(PreparedSshFiles {
            listen_addr: sta_ip,
            port: self.config.port,
            host_key_path: self.config.host_key_path.clone(),
            host_cert_path,
            authorized_keys_path,
            sshd_config_path,
            pid_path,
            host_key_ephemeral,
            authorized_keys_ephemeral,
        })
    }

    /// Start OpenSSH `sshd -D -e -f <conf>` bound to `listen_ip` (e.g. `0.0.0.0` for all active
    /// interfaces in Developer Mode) without coupling to a Wi-Fi STA firewall interface.
    pub fn start_standing(
        &mut self,
        listen_ip: Ipv4Addr,
        seed_authorized_keys: &[String],
    ) -> Result<&PreparedSshFiles, SshError> {
        if self.is_running() {
            return Err(SshError::InvalidConfig(
                "SSH debug session is already running".to_string(),
            ));
        }

        let files = self.prepare_files(listen_ip, seed_authorized_keys)?;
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
    /// remove ephemeral runtime config and keys (preserving persistent host and authorized keys).
    pub fn stop_standing(&mut self) {
        self.stop_process_and_cleanup();
    }

    /// Start OpenSSH `sshd -D -e -f <conf>` bound to `sta_ip` and open TCP `port` in
    /// `GREENLIGHT_STA_IN` on `sta_iface` (failing closed and closing TCP `port` on spawn error).
    pub fn start(
        &mut self,
        sta_iface: &str,
        sta_ip: Ipv4Addr,
        seed_authorized_keys: &[String],
        platform: &mut dyn WifiPlatform,
    ) -> Result<&PreparedSshFiles, SshError> {
        let _ = self.start_standing(sta_ip, seed_authorized_keys)?;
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

/// Detect an optional valid non-symlink OpenSSH host certificate at `<host_key_path>-cert.pub`.
/// Returns `None` if absent, a symlink, group/world-writable, invalid path, or not a valid OpenSSH
/// host certificate (`SSH_CERT_TYPE_HOST == 2`).
pub fn detect_optional_host_certificate(host_key_path: &Path) -> Option<PathBuf> {
    let cert_path = host_certificate_path(host_key_path);
    check_config_path("HostCertificate", &cert_path).ok()?;
    validate_openssh_host_cert_file(&cert_path).then_some(cert_path)
}

/// Render a strict, hardened `sshd_config` binding `ListenAddress <sta_ip>:<port>`, pointing
/// `AuthorizedKeysFile` directly at `authorized_keys_path`, with optional OpenSSH
/// `AuthorizedKeysCommand <bin> ssh-auth %u %t %k %f` for ADB-style interactive approval.
pub fn render_sshd_config(
    sta_ip: Ipv4Addr,
    port: u16,
    host_key_path: &Path,
    authorized_keys_path: &Path,
    pid_path: &Path,
    auth_command_bin: Option<&Path>,
) -> Result<String, SshError> {
    let auth_cmd = auth_command_bin.map(|bin| SshAuthCommandConfig {
        bin,
        sock_path: None,
    });
    render_sshd_config_with_auth(
        sta_ip,
        port,
        host_key_path,
        None,
        authorized_keys_path,
        pid_path,
        auth_cmd,
    )
}

/// Render a strict, hardened `sshd_config` with optional `HostCertificate` (right after `HostKey`),
/// explicit `--sock` flag on `AuthorizedKeysCommand`, and native `AuthorizedKeysFile`.
pub fn render_sshd_config_with_auth(
    sta_ip: Ipv4Addr,
    port: u16,
    host_key_path: &Path,
    host_cert_path: Option<&Path>,
    authorized_keys_path: &Path,
    pid_path: &Path,
    auth_command: Option<SshAuthCommandConfig<'_>>,
) -> Result<String, SshError> {
    validate_ssh_listen_ip(sta_ip)?;
    if port == 0 {
        return Err(SshError::InvalidConfig("SSH port must be >= 1".to_string()));
    }
    let hk = check_config_path("HostKey", host_key_path)?;
    let hc = host_cert_path
        .map(|p| check_config_path("HostCertificate", p))
        .transpose()?;
    let ak = check_config_path("AuthorizedKeysFile", authorized_keys_path)?;
    let pid = check_config_path("PidFile", pid_path)?;

    let mut conf = format!(
        "\
Port {port}
AddressFamily inet
ListenAddress {sta_ip}:{port}
HostKey {hk}
"
    );
    if let Some(cert) = hc {
        conf.push_str(&format!("HostCertificate {cert}\n"));
    }
    conf.push_str(&format!(
        "\
PidFile {pid}
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
PubkeyAuthentication yes
AuthorizedKeysFile {ak}
"
    ));

    if let Some(cmd) = auth_command {
        let cmd_str = check_config_path("AuthorizedKeysCommand", cmd.bin)?;
        let mut line = format!("AuthorizedKeysCommand {cmd_str} ssh-auth");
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

fn verify_persistent_authorized_keys(
    path: &Path,
    allow_interactive_auth: bool,
) -> Result<(), SshError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(SshError::Io(format!(
                    "authorized_keys {} is not a regular non-symlink file",
                    path.display()
                )));
            }
            let mode = meta.permissions().mode() & 0o777;
            if (mode & 0o077) != 0
                && let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                && (mode & 0o022) != 0
            {
                return Err(SshError::Io(format!(
                    "tighten group/world-writable authorized_keys {} permissions to 0600: {e}",
                    path.display()
                )));
            }
            if !allow_interactive_auth && count_authorized_keys_file(path) == 0 {
                return Err(SshError::InvalidConfig(
                    "at least one authorized key or cert-authority line is required".to_string(),
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if allow_interactive_auth {
                Ok(())
            } else {
                Err(SshError::InvalidConfig(
                    "at least one authorized key or cert-authority line is required".to_string(),
                ))
            }
        }
        Err(e) => Err(SshError::Io(format!(
            "stat authorized_keys {}: {e}",
            path.display()
        ))),
    }
}

fn cleanup_prepared_files(files: &PreparedSshFiles) {
    let _ = remove_wpa_config_secure(&files.sshd_config_path);
    if files.authorized_keys_ephemeral {
        let _ = remove_wpa_config_secure(&files.authorized_keys_path);
    }
    let _ = fs::remove_file(&files.pid_path);
    if files.host_key_ephemeral {
        let _ = remove_wpa_config_secure(&files.host_key_path);
    }
}
