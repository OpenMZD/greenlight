// SPDX-License-Identifier: GPL-3.0-or-later
//! OpenSSH `authorized_keys` / `cert-authority` line formatting and atomic persistence helpers
//! for [`super::SshAuthBroker`].

use super::{BrokerResponse, SshAuthError, SshAuthPrompt};
use crate::config::{append_authorized_key_file, validate_ssh_authorized_key_line};
use std::path::Path;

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

pub(super) fn build_allow_line(prompt: &SshAuthPrompt) -> Result<String, SshAuthError> {
    let line = if prompt.is_certificate {
        let ca_type = prompt
            .ca_key_type
            .as_deref()
            .ok_or_else(|| SshAuthError::InvalidRequest("missing CA key type".to_string()))?;
        let ca_b64 = prompt
            .ca_pubkey_b64
            .as_deref()
            .ok_or_else(|| SshAuthError::InvalidRequest("missing CA key blob".to_string()))?;
        // Never mirror untrusted principals from the incoming certificate: bind strictly to `"root"`.
        let root_only = ["root".to_string()];
        format_cert_authority_line(ca_type, ca_b64, &root_only)
    } else {
        format!("{} {}", prompt.key_type, prompt.key_blob_b64)
    };
    validate_ssh_authorized_key_line(&line)
        .map_err(|e| SshAuthError::InvalidRequest(e.to_string()))?;
    Ok(line)
}

/// Format, validate, and atomically append an approved plain public key or `cert-authority` line
/// into `authorized_keys_path` (`0600`) so OpenSSH `AuthorizedKeysFile` handles phase-2 signed
/// auth and all subsequent logins natively.
pub(super) fn persist_approved_line(
    authorized_keys_path: &Path,
    prompt: &SshAuthPrompt,
) -> Result<(BrokerResponse, String), SshAuthError> {
    let line = build_allow_line(prompt)?;
    append_authorized_key_file(authorized_keys_path, &line)
        .map_err(|e| SshAuthError::Config(e.to_string()))?;
    Ok((
        BrokerResponse::Allow {
            authorized_line: line.clone(),
        },
        line,
    ))
}
