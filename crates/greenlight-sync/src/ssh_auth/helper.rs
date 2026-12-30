// SPDX-License-Identifier: GPL-3.0-or-later
//! OpenSSH `AuthorizedKeysCommand` helper (`greenlight-sync ssh-auth [--sock <PATH>] %u %t %k %f`).
//!
//! Already-approved keys and `cert-authority` User CAs are evaluated natively by OpenSSH via
//! `AuthorizedKeysFile` before `sshd` ever spawns this helper. This command validates incoming
//! requests fail-closed and forwards only unapproved logins over the local `0600`
//! [`super::SshAuthBroker`] Unix socket (60 s ADB dash modal and 10 s `AllowOnce` phase-2 grace).

use super::{
    BrokerRequest, BrokerResponse, DEFAULT_SSH_AUTH_SOCK_PATH, MAX_IPC_LINE_BYTES,
    validate_and_build_prompt,
};
use crate::config::validate_ssh_authorized_key_line;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Environment variable overriding the broker Unix socket path (for tests/sim).
pub const SSH_AUTH_SOCK_ENV: &str = "GREENLIGHT_SSH_AUTH_SOCK";

/// Default read timeout waiting for an on-screen ADB-style driver decision (25 s).
pub const DEFAULT_HELPER_READ_TIMEOUT_SECS: u64 = 25;

/// Parsed CLI invocation for `greenlight-sync ssh-auth [--sock <PATH>] <user> <key_type> <base64_blob> <fingerprint>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshAuthCliInvocation {
    pub sock_path: PathBuf,
    pub user: String,
    pub key_type: String,
    pub key_blob_b64: String,
    pub fingerprint: String,
}

/// Parse optional `--sock <ABS_PATH>` preceding OpenSSH's 4 positional `%u %t %k %f` arguments.
/// Explicit `--sock` survives `sshd` environment scrubbing; unspecified paths fall back to
/// `GREENLIGHT_SSH_AUTH_SOCK` or [`DEFAULT_SSH_AUTH_SOCK_PATH`].
pub fn parse_ssh_auth_cli_args(args: &[String]) -> Option<SshAuthCliInvocation> {
    let mut idx = 0;
    let mut explicit_sock: Option<PathBuf> = None;

    while idx < args.len() {
        match args[idx].as_str() {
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

    Some(SshAuthCliInvocation {
        sock_path,
        user: rem[0].clone(),
        key_type: rem[1].clone(),
        key_blob_b64: rem[2].clone(),
        fingerprint: rem[3].clone(),
    })
}

/// CLI entrypoint for `greenlight-sync ssh-auth [--sock <PATH>] <user> <key_type> <base64_blob> <fingerprint>`.
///
/// Prints a single validated `authorized_keys` / `cert-authority` line on allow, or prints
/// nothing on deny, always returning `0` so OpenSSH handles denial cleanly without noisy errors.
pub fn run_ssh_auth_cli(args: &[String]) -> i32 {
    let Some(inv) = parse_ssh_auth_cli_args(args) else {
        return 0;
    };

    if let Some(line) = evaluate_ssh_auth(
        &inv.user,
        &inv.key_type,
        &inv.key_blob_b64,
        &inv.fingerprint,
        &inv.sock_path,
        Duration::from_secs(DEFAULT_HELPER_READ_TIMEOUT_SECS),
    ) {
        println!("{line}");
    }
    0
}

/// Validate an `AuthorizedKeysCommand` invocation fail-closed and query the live
/// [`super::SshAuthBroker`] Unix socket with a bounded read timeout.
pub fn evaluate_ssh_auth(
    user: &str,
    key_type: &str,
    key_blob_b64: &str,
    fingerprint: &str,
    sock_path: &Path,
    read_timeout: Duration,
) -> Option<String> {
    let req = BrokerRequest {
        user: user.to_string(),
        key_type: key_type.to_string(),
        key_blob_b64: key_blob_b64.to_string(),
        fingerprint: fingerprint.to_string(),
    };
    let _prompt = validate_and_build_prompt(0, &req).ok()?;
    query_broker_socket(sock_path, &req, read_timeout)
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
