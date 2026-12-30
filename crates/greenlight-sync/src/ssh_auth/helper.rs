// SPDX-License-Identifier: GPL-3.0-or-later
//! OpenSSH `AuthorizedKeysCommand` helper (`greenlight-sync ssh-auth %u %t %k %f`).
//!
//! Performs 0 ms saved-config matching first (plain keys AND OpenSSH CA certs), falling back to
//! the local `0600` [`super::SshAuthBroker`] Unix socket with a strict `<= 25 s` read timeout.

use super::{
    BrokerRequest, BrokerResponse, DEFAULT_SSH_AUTH_SOCK_PATH, MAX_IPC_LINE_BYTES, SshAuthPrompt,
    validate_and_build_prompt,
};
use crate::config::{DEFAULT_STATE_DIR, DevSyncConfig, validate_ssh_authorized_key_line};
use crate::crypto::ct_eq_bytes;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Environment variable overriding the broker Unix socket path (for tests/sim).
pub const SSH_AUTH_SOCK_ENV: &str = "GREENLIGHT_SSH_AUTH_SOCK";

/// Environment variable overriding `<state_dir>` containing `dev-sync.json` (for tests/sim).
pub const SSH_AUTH_STATE_DIR_ENV: &str = "GREENLIGHT_STATE_DIR";

/// Default read timeout waiting for an on-screen ADB-style driver decision (25 s).
pub const DEFAULT_HELPER_READ_TIMEOUT_SECS: u64 = 25;

/// Parsed CLI invocation for `greenlight-sync ssh-auth [--state-dir <DIR> | --no-state-dir] [--sock <PATH>] <user> <key_type> <base64_blob> <fingerprint>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshAuthCliInvocation {
    pub state_dir: Option<PathBuf>,
    pub sock_path: PathBuf,
    pub user: String,
    pub key_type: String,
    pub key_blob_b64: String,
    pub fingerprint: String,
}

/// Parse optional `--state-dir` / `--no-state-dir` / `--sock` flags preceding OpenSSH's 4
/// positional `%u %t %k %f` arguments. Explicit CLI flags survive `sshd` environment scrubbing;
/// unspecified paths fall back to `GREENLIGHT_STATE_DIR` / `GREENLIGHT_SSH_AUTH_SOCK` / defaults.
pub fn parse_ssh_auth_cli_args(args: &[String]) -> Option<SshAuthCliInvocation> {
    let mut idx = 0;
    let mut explicit_state_dir: Option<Option<PathBuf>> = None;
    let mut explicit_sock: Option<PathBuf> = None;

    while idx < args.len() {
        match args[idx].as_str() {
            "--state-dir" => {
                let val = args.get(idx + 1)?;
                if val.is_empty() || !Path::new(val).is_absolute() {
                    return None;
                }
                explicit_state_dir = Some(Some(PathBuf::from(val)));
                idx += 2;
            }
            "--no-state-dir" => {
                explicit_state_dir = Some(None);
                idx += 1;
            }
            "--sock" => {
                let val = args.get(idx + 1)?;
                if val.is_empty() || !Path::new(val).is_absolute() {
                    return None;
                }
                explicit_sock = Some(PathBuf::from(val));
                idx += 2;
            }
            _ => break,
        }
    }

    let rem = &args[idx..];
    if rem.len() != 4 {
        return None;
    }

    let sock_path = explicit_sock.unwrap_or_else(|| {
        std::env::var_os(SSH_AUTH_SOCK_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SSH_AUTH_SOCK_PATH))
    });
    let state_dir = match explicit_state_dir {
        Some(opt) => opt,
        None => Some(
            std::env::var_os(SSH_AUTH_STATE_DIR_ENV)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_STATE_DIR)),
        ),
    };

    Some(SshAuthCliInvocation {
        state_dir,
        sock_path,
        user: rem[0].clone(),
        key_type: rem[1].clone(),
        key_blob_b64: rem[2].clone(),
        fingerprint: rem[3].clone(),
    })
}

/// CLI entrypoint for `greenlight-sync ssh-auth [--state-dir <DIR> | --no-state-dir] [--sock <PATH>] <user> <key_type> <base64_blob> <fingerprint>`.
///
/// Prints a single validated `authorized_keys` / `cert-authority` line on allow, or prints
/// nothing on deny, always returning `0` so OpenSSH handles denial cleanly without noisy errors.
pub fn run_ssh_auth_cli(args: &[String]) -> i32 {
    let Some(inv) = parse_ssh_auth_cli_args(args) else {
        return 0;
    };

    if let Some(line) = evaluate_ssh_auth_opt(
        &inv.user,
        &inv.key_type,
        &inv.key_blob_b64,
        &inv.fingerprint,
        inv.state_dir.as_deref(),
        &inv.sock_path,
        Duration::from_secs(DEFAULT_HELPER_READ_TIMEOUT_SECS),
    ) {
        println!("{line}");
    }
    0
}

/// Evaluate an `AuthorizedKeysCommand` invocation against saved [`DevSyncConfig`] (0 ms fast
/// path) and, if not yet trusted, against the live [`super::SshAuthBroker`] Unix socket.
pub fn evaluate_ssh_auth(
    user: &str,
    key_type: &str,
    key_blob_b64: &str,
    fingerprint: &str,
    state_dir: &Path,
    sock_path: &Path,
    read_timeout: Duration,
) -> Option<String> {
    evaluate_ssh_auth_opt(
        user,
        key_type,
        key_blob_b64,
        fingerprint,
        Some(state_dir),
        sock_path,
        read_timeout,
    )
}

/// Variant of [`evaluate_ssh_auth`] accepting `state_dir: Option<&Path>` so ephemeral Live-USB
/// Try sessions (`None`) skip persistent disk lookup and query ONLY the live broker socket.
pub fn evaluate_ssh_auth_opt(
    user: &str,
    key_type: &str,
    key_blob_b64: &str,
    fingerprint: &str,
    state_dir: Option<&Path>,
    sock_path: &Path,
    read_timeout: Duration,
) -> Option<String> {
    let req = BrokerRequest {
        user: user.to_string(),
        key_type: key_type.to_string(),
        key_blob_b64: key_blob_b64.to_string(),
        fingerprint: fingerprint.to_string(),
    };
    let prompt = validate_and_build_prompt(0, &req).ok()?;

    // 1. 0 ms fast path: already trusted in persisted `<state_dir>/dev-sync.json`
    if let Some(dir) = state_dir
        && let Ok(Some(cfg)) = DevSyncConfig::load_from_dir(dir)
        && let Some(saved_line) = find_saved_authorized_line(&cfg, &prompt)
    {
        return Some(saved_line);
    }

    // 2. Interactive fallback: query local 0600 broker Unix socket with bounded read timeout
    query_broker_socket(sock_path, &req, read_timeout)
}

/// Check if `prompt` is already authorized by `cfg.ssh_authorized_keys` or
/// `cfg.ssh_trusted_user_ca_keys`, returning the validated line to emit to OpenSSH stdout.
pub fn find_saved_authorized_line(cfg: &DevSyncConfig, prompt: &SshAuthPrompt) -> Option<String> {
    if prompt.is_certificate {
        let ca_type = prompt.ca_key_type.as_deref()?;
        let ca_b64 = prompt.ca_pubkey_b64.as_deref()?;

        // Check `cert-authority` lines in `ssh_authorized_keys` first (preserves any configured principals).
        for entry in &cfg.ssh_authorized_keys {
            if let Some((is_ca, kt, blob)) = parse_key_entry_parts(entry)
                && is_ca
                && kt == ca_type
                && ct_eq_bytes(blob.as_bytes(), ca_b64.as_bytes())
                && validate_ssh_authorized_key_line(entry).is_ok()
            {
                return Some(entry.clone());
            }
        }

        // Check standalone `ssh_trusted_user_ca_keys`. Never mirror untrusted cert principals
        // from the incoming certificate: always bind authorization strictly to principal `"root"`,
        // matching OpenSSH `TrustedUserCAKeys` semantics for `user == "root"`.
        for entry in &cfg.ssh_trusted_user_ca_keys {
            if let Some((false, kt, blob)) = parse_key_entry_parts(entry)
                && kt == ca_type
                && ct_eq_bytes(blob.as_bytes(), ca_b64.as_bytes())
            {
                let root_only = ["root".to_string()];
                let line = format_cert_authority_line(ca_type, ca_b64, &root_only);
                if validate_ssh_authorized_key_line(&line).is_ok() {
                    return Some(line);
                }
            }
        }
        return None;
    }

    for entry in &cfg.ssh_authorized_keys {
        if let Some((false, kt, blob)) = parse_key_entry_parts(entry)
            && kt == prompt.key_type
            && ct_eq_bytes(blob.as_bytes(), prompt.key_blob_b64.as_bytes())
            && validate_ssh_authorized_key_line(entry).is_ok()
        {
            return Some(entry.clone());
        }
    }
    None
}

/// Format an OpenSSH `cert-authority` line scoped to `principals` (when non-empty).
pub fn format_cert_authority_line(
    ca_key_type: &str,
    ca_pubkey_b64: &str,
    principals: &[String],
) -> String {
    if principals.is_empty() {
        format!("cert-authority {ca_key_type} {ca_pubkey_b64}")
    } else {
        let joined = principals.join(",");
        format!("cert-authority,principals=\"{joined}\" {ca_key_type} {ca_pubkey_b64}")
    }
}

fn parse_key_entry_parts(line: &str) -> Option<(bool, &str, &str)> {
    let mut parts = line.split_whitespace();
    let first = parts.next()?;
    if first.contains("cert-authority") {
        let kt = parts.next()?;
        let blob = parts.next()?;
        Some((true, kt, blob))
    } else {
        let blob = parts.next()?;
        Some((false, first, blob))
    }
}

fn query_broker_socket(
    sock_path: &Path,
    req: &BrokerRequest,
    read_timeout: Duration,
) -> Option<String> {
    let mut stream = UnixStream::connect(sock_path).ok()?;
    let clamped_read = read_timeout.clamp(
        Duration::from_secs(1),
        Duration::from_secs(DEFAULT_HELPER_READ_TIMEOUT_SECS),
    );
    let _ = stream.set_read_timeout(Some(clamped_read));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let mut payload = serde_json::to_string(req).ok()?;
    payload.push('\n');
    stream.write_all(payload.as_bytes()).ok()?;
    stream.flush().ok()?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_IPC_LINE_BYTES));
    reader.read_line(&mut line).ok()?;
    let resp: BrokerResponse = serde_json::from_str(line.trim()).ok()?;
    match resp {
        BrokerResponse::Allow { authorized_line } => {
            validate_ssh_authorized_key_line(&authorized_line).ok()?;
            Some(authorized_line)
        }
        BrokerResponse::Deny => None,
    }
}
