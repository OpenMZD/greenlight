// SPDX-License-Identifier: GPL-3.0-or-later
//! Authorized-key formatting and atomic `dev-sync.json` persistence helpers for [`super::SshAuthBroker`].

use super::helper::format_cert_authority_line;
use super::{BrokerResponse, SshAuthError, SshAuthPrompt};
use crate::config::{
    DevSyncConfig, validate_ssh_authorized_key_line, validate_ssh_trusted_ca_key_line,
};
use std::path::Path;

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
        let root_only = ["root".to_string()];
        format_cert_authority_line(ca_type, ca_b64, &root_only)
    } else {
        format!("{} {}", prompt.key_type, prompt.key_blob_b64)
    };
    validate_ssh_authorized_key_line(&line)
        .map_err(|e| SshAuthError::InvalidRequest(e.to_string()))?;
    Ok(line)
}

pub(super) fn persist_key_and_build_reply(
    state_dir: Option<&Path>,
    prompt: &SshAuthPrompt,
) -> Result<(BrokerResponse, Option<DevSyncConfig>), SshAuthError> {
    let line = format!("{} {}", prompt.key_type, prompt.key_blob_b64);
    validate_ssh_authorized_key_line(&line)
        .map_err(|e| SshAuthError::InvalidRequest(e.to_string()))?;

    let mut cfg = match state_dir {
        Some(dir) => DevSyncConfig::load_from_dir(dir)
            .map_err(|e| SshAuthError::Config(e.to_string()))?
            .unwrap_or_default(),
        None => DevSyncConfig::default(),
    };
    if !cfg.ssh_authorized_keys.contains(&line) {
        cfg.ssh_authorized_keys.push(line.clone());
    }
    if let Some(dir) = state_dir {
        cfg.save_to_dir(dir)
            .map_err(|e| SshAuthError::Config(e.to_string()))?;
    }
    Ok((
        BrokerResponse::Allow {
            authorized_line: line,
        },
        Some(cfg),
    ))
}

pub(super) fn persist_ca_and_build_reply(
    state_dir: Option<&Path>,
    prompt: &SshAuthPrompt,
) -> Result<(BrokerResponse, Option<DevSyncConfig>), SshAuthError> {
    let ca_type = prompt
        .ca_key_type
        .as_deref()
        .ok_or_else(|| SshAuthError::InvalidRequest("missing CA key type".to_string()))?;
    let ca_b64 = prompt
        .ca_pubkey_b64
        .as_deref()
        .ok_or_else(|| SshAuthError::InvalidRequest("missing CA key blob".to_string()))?;
    let trusted_ca_line = format!("{ca_type} {ca_b64}");
    validate_ssh_trusted_ca_key_line(&trusted_ca_line)
        .map_err(|e| SshAuthError::InvalidRequest(e.to_string()))?;

    let root_only = ["root".to_string()];
    let auth_ca_line = format_cert_authority_line(ca_type, ca_b64, &root_only);
    validate_ssh_authorized_key_line(&auth_ca_line)
        .map_err(|e| SshAuthError::InvalidRequest(e.to_string()))?;

    let mut cfg = match state_dir {
        Some(dir) => DevSyncConfig::load_from_dir(dir)
            .map_err(|e| SshAuthError::Config(e.to_string()))?
            .unwrap_or_default(),
        None => DevSyncConfig::default(),
    };
    if !cfg.ssh_trusted_user_ca_keys.contains(&trusted_ca_line) {
        cfg.ssh_trusted_user_ca_keys.push(trusted_ca_line);
    }
    if let Some(dir) = state_dir {
        cfg.save_to_dir(dir)
            .map_err(|e| SshAuthError::Config(e.to_string()))?;
    }
    Ok((
        BrokerResponse::Allow {
            authorized_line: auth_ca_line,
        },
        Some(cfg),
    ))
}
