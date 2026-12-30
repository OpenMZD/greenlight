// SPDX-License-Identifier: GPL-3.0-or-later
//! ADB-style OpenSSH `AuthorizedKeysCommand` approval types, prompt validation,
//! daemon-side Unix socket broker ([`SshAuthBroker`]), and CLI helper ([`run_ssh_auth_cli`]).

mod broker;
mod helper;
mod persist;

pub use broker::{
    DEFAULT_ALLOW_ONCE_GRACE_SECS, DEFAULT_AUTHORIZE_WINDOW_SECS, DEFAULT_SSH_AUTH_SOCK_PATH,
    SshAuthBroker, SshAuthBrokerConfig,
};
pub use helper::{
    DEFAULT_HELPER_READ_TIMEOUT_SECS, SSH_AUTH_SOCK_ENV, SSH_AUTH_STATE_DIR_ENV,
    SshAuthCliInvocation, evaluate_ssh_auth, evaluate_ssh_auth_opt, find_saved_authorized_line,
    format_cert_authority_line, parse_ssh_auth_cli_args, run_ssh_auth_cli,
};

use crate::config::validate_ssh_authorized_key_line;
use crate::crypto::{
    base64_decode_strict, ct_eq_bytes, format_ssh_sha256_fingerprint, is_openssh_cert_type,
    parse_openssh_user_cert,
};
use serde::{Deserialize, Serialize};
use std::fmt;

pub(super) const MAX_IPC_LINE_BYTES: u64 = 8 * 1024;

/// Errors returned by [`SshAuthBroker`] or the `ssh-auth` CLI helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshAuthError {
    InvalidRequest(String),
    Io(String),
    NoPendingRequest,
    RequestMismatch { expected: u64, got: u64 },
    Config(String),
}

impl fmt::Display for SshAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(s) => write!(f, "invalid SSH auth request: {s}"),
            Self::Io(s) => write!(f, "SSH auth IPC I/O error: {s}"),
            Self::NoPendingRequest => write!(f, "no pending SSH authorization prompt"),
            Self::RequestMismatch { expected, got } => write!(
                f,
                "SSH auth request_id mismatch (expected {expected}, got {got})"
            ),
            Self::Config(s) => write!(f, "SSH auth config persistence error: {s}"),
        }
    }
}

impl std::error::Error for SshAuthError {}

/// On-screen ADB-style approval prompt surfaced by [`SshAuthBroker`] to `greenlight-daemon` / Kodo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshAuthPrompt {
    pub request_id: u64,
    pub user: String,
    pub key_type: String,
    pub key_blob_b64: String,
    pub fingerprint: String,
    pub is_certificate: bool,
    pub cert_key_id: Option<String>,
    pub cert_principals: Vec<String>,
    pub ca_key_type: Option<String>,
    pub ca_pubkey_b64: Option<String>,
    pub ca_fingerprint: Option<String>,
}

/// Driver decision submitted from the Kodo on-screen approval modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SshAuthDecision {
    AllowOnce,
    AlwaysAllow,
    TrustCa,
    Deny,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct BrokerRequest {
    pub(super) user: String,
    pub(super) key_type: String,
    pub(super) key_blob_b64: String,
    pub(super) fingerprint: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum BrokerResponse {
    Allow { authorized_line: String },
    Deny,
}

pub(super) fn validate_and_build_prompt(
    request_id: u64,
    req: &BrokerRequest,
) -> Result<SshAuthPrompt, SshAuthError> {
    if req.user != "root" {
        return Err(SshAuthError::InvalidRequest(
            "only root SSH authorization is supported".to_string(),
        ));
    }
    check_token_clean("key_type", &req.key_type, 96)?;
    check_token_clean("key_blob_b64", &req.key_blob_b64, 4_096)?;
    check_token_clean("fingerprint", &req.fingerprint, 128)?;

    let decoded = base64_decode_strict(&req.key_blob_b64)
        .map_err(|e| SshAuthError::InvalidRequest(format!("invalid key base64: {e}")))?;

    if is_openssh_cert_type(&req.key_type) {
        let cert = parse_openssh_user_cert(&req.key_type, &decoded)
            .map_err(|e| SshAuthError::InvalidRequest(format!("invalid OpenSSH cert: {e}")))?;
        // OpenSSH `sshd` `%f` hashes the plain subject public key (`force_plain=1`), matching
        // `cert.cert_fingerprint` and `ssh-keygen -lf`.
        if !ct_eq_bytes(cert.cert_fingerprint.as_bytes(), req.fingerprint.as_bytes()) {
            return Err(SshAuthError::InvalidRequest(
                "SSH certificate fingerprint does not match subject key".to_string(),
            ));
        }
        return Ok(SshAuthPrompt {
            request_id,
            user: req.user.clone(),
            key_type: req.key_type.clone(),
            key_blob_b64: req.key_blob_b64.clone(),
            fingerprint: cert.cert_fingerprint,
            is_certificate: true,
            cert_key_id: Some(cert.key_id),
            cert_principals: cert.valid_principals,
            ca_key_type: Some(cert.ca_key_type),
            ca_pubkey_b64: Some(cert.ca_pubkey_b64),
            ca_fingerprint: Some(cert.ca_fingerprint),
        });
    }

    let computed_fp = format_ssh_sha256_fingerprint(&decoded);
    if !ct_eq_bytes(computed_fp.as_bytes(), req.fingerprint.as_bytes()) {
        return Err(SshAuthError::InvalidRequest(
            "SSH fingerprint does not match key blob".to_string(),
        ));
    }

    let candidate_line = format!("{} {}", req.key_type, req.key_blob_b64);
    validate_ssh_authorized_key_line(&candidate_line)
        .map_err(|e| SshAuthError::InvalidRequest(e.to_string()))?;

    Ok(SshAuthPrompt {
        request_id,
        user: req.user.clone(),
        key_type: req.key_type.clone(),
        key_blob_b64: req.key_blob_b64.clone(),
        fingerprint: computed_fp,
        is_certificate: false,
        cert_key_id: None,
        cert_principals: Vec::new(),
        ca_key_type: None,
        ca_pubkey_b64: None,
        ca_fingerprint: None,
    })
}

fn check_token_clean(name: &str, s: &str, max_len: usize) -> Result<(), SshAuthError> {
    if s.is_empty() || s.len() > max_len || s.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(SshAuthError::InvalidRequest(format!(
            "invalid {name} argument"
        )));
    }
    Ok(())
}
