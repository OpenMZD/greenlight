// SPDX-License-Identifier: GPL-3.0-or-later
//! Stage 2 boot-error dismissal (`POST /api/clear-boot-error`) and streaming `.mzd` / `.zip`
//! Two-Stage update staging (`POST /api/update`) handlers for the parked Kodo Companion micro-HTTP
//! server.

use super::ServerState;
use super::api::{refresh_non_companion_fields_from_disk, send_json_error, send_state_json};
use super::http::{HttpRequestHead, ReadReqError, stream_body_to_writer, write_response};
use crate::ota::{
    MAX_STAGED_UPDATE_ZIP_BYTES, MIN_STAGED_UPDATE_FREE_BYTES, OtaError,
    check_staged_update_free_space, cleanup_stale_staged_dirs, clear_last_boot_error,
    remove_staged_update_dir, stage_zip_update_to_p4_with_min_free_cancelable,
};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::TcpStream;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Overall streaming deadline for up to 64 MiB `.mzd`/`.zip` uploads over 2.4 GHz CarPlay SoftAP.
const UPDATE_UPLOAD_DEADLINE: Duration = Duration::from_secs(180);
const UPLOAD_TMP_PREFIX: &str = ".upload-update.zip.tmp.";

static UPLOAD_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Error returned by [`super::ApplyStagedUpdateFn`] so `POST /api/update` distinguishes interlock
/// or Layer-1 verification rejections (`409 Conflict`) from internal failures (`500`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyStagedUpdateError {
    /// Vehicle interlock, Live-USB Try mode, Layer-1 rejection, or ApplyStaged unavailable (`409`).
    Unavailable(String),
    /// Unexpected internal failure (`500`).
    Internal(String),
}

struct UploadTempGuard {
    path: PathBuf,
}

impl Drop for UploadTempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) fn handle_api_clear_boot_error(stream: &mut TcpStream, state: &ServerState) {
    if let Some(dir) = state.mzd_persist_dir.as_deref()
        && let Err(e) = clear_last_boot_error(dir)
    {
        send_json_error(stream, 500, &format!("failed clearing boot error: {e}"));
        return;
    }

    let mut cfg = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    refresh_non_companion_fields_from_disk(state.state_dir.as_deref(), &mut cfg);
    send_state_json(stream, &cfg, state);
}

pub(super) fn handle_api_post_update(
    stream: &mut TcpStream,
    head: HttpRequestHead,
    state: &ServerState,
) {
    if !has_zip_upload_content_type(&head.headers) {
        send_json_error(
            stream,
            415,
            "Content-Type must be application/zip or application/octet-stream",
        );
        return;
    }

    let persist_root = match state.check_can_install_update() {
        Ok(dir) => dir.to_path_buf(),
        Err(reason) => {
            send_json_error(stream, 409, &reason);
            return;
        }
    };

    if head.content_len == 0 {
        send_json_error(stream, 400, "Update archive is empty");
        return;
    }
    if head.content_len > MAX_STAGED_UPDATE_ZIP_BYTES {
        send_json_error(stream, 413, "Update archive exceeds 64 MiB limit");
        return;
    }

    let Ok(_update_guard) = state.update_lock.try_lock() else {
        send_json_error(stream, 409, "Another system update is already in progress");
        return;
    };

    // Reclaim any interrupted upload files AND stale staged-update.{tmp,prev} directories strictly
    // before measuring free space so prior ACC-OFF power cuts never lock out future updates.
    if let Err(msg) = reclaim_stale_update_temps(&persist_root) {
        send_json_error(stream, 500, &msg);
        return;
    }

    let min_free = state
        .min_update_free_bytes
        .unwrap_or(MIN_STAGED_UPDATE_FREE_BYTES);
    let upfront_required = head.content_len.saturating_add(min_free);
    if let Err(e) = check_staged_update_free_space(&persist_root, upfront_required) {
        let (status, msg) = map_ota_error_to_http(&e);
        send_json_error(stream, status, &msg);
        return;
    }

    state.mark_client_connected();

    let (tmp_path, mut tmp_file) = match create_upload_temp_file(&persist_root) {
        Ok(pair) => pair,
        Err(msg) => {
            send_json_error(stream, 500, &msg);
            return;
        }
    };
    let tmp_guard = UploadTempGuard {
        path: tmp_path.clone(),
    };

    if head
        .headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
        && (stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() || stream.flush().is_err())
    {
        return;
    }

    let upload_deadline = Instant::now() + UPDATE_UPLOAD_DEADLINE;
    if let Err(err) = stream_body_to_writer(
        stream,
        &head,
        &mut tmp_file,
        &state.cancel,
        &state.saved,
        upload_deadline,
    ) {
        respond_upload_stream_error(stream, err);
        return;
    }
    drop(tmp_file);

    let receipt = match stage_zip_update_to_p4_with_min_free_cancelable(
        &tmp_path,
        &persist_root,
        min_free,
        Some(&state.cancel),
    ) {
        Ok(r) => r,
        Err(OtaError::Cancelled) => return,
        Err(e) => {
            let (status, msg) = map_ota_error_to_http(&e);
            send_json_error(stream, status, &msg);
            return;
        }
    };
    drop(tmp_guard);

    if let Err(reason) = state.check_can_install_update() {
        let _ = remove_staged_update_dir(&persist_root);
        send_json_error(stream, 409, &reason);
        return;
    }
    let Some(ref trigger) = state.on_apply_staged_update else {
        let _ = remove_staged_update_dir(&persist_root);
        send_json_error(stream, 409, "System update trigger is unavailable");
        return;
    };
    // Synchronous Layer-1 verification & commit trigger: only report `200 OK { rebooting: true }`
    // after the supervisor receives an honest `HalFrame::Ack(Ok)` from `mzdd`. On any rejection
    // or failure, remove `<persist_root>/staged-update` so failed bundles never strand ~55 MiB.
    if let Err(err) = trigger(&receipt) {
        let _ = remove_staged_update_dir(&persist_root);
        match err {
            ApplyStagedUpdateError::Unavailable(msg) => send_json_error(stream, 409, &msg),
            ApplyStagedUpdateError::Internal(msg) => send_json_error(stream, 500, &msg),
        }
        return;
    }

    let _ = write_response(
        stream,
        200,
        "application/json; charset=utf-8",
        "{\"ok\":true,\"rebooting\":true}\n",
    );
}

fn respond_upload_stream_error(stream: &mut TcpStream, err: ReadReqError) {
    match err {
        ReadReqError::Cancelled => {}
        ReadReqError::StorageFull => {
            send_json_error(
                stream,
                507,
                "Not enough free storage on car for system update",
            );
        }
        ReadReqError::HttpStatus(408) => {
            send_json_error(stream, 408, "Upload timed out before completion");
        }
        ReadReqError::HttpStatus(400) => {
            send_json_error(stream, 400, "Connection closed before upload completed");
        }
        ReadReqError::HttpStatus(status) => {
            send_json_error(stream, status, "Failed receiving update archive");
        }
    }
}

fn has_zip_upload_content_type(headers: &BTreeMap<String, String>) -> bool {
    let Some(ct) = headers.get("content-type") else {
        return false;
    };
    let media = ct.split(';').next().unwrap_or("").trim();
    media.eq_ignore_ascii_case("application/zip")
        || media.eq_ignore_ascii_case("application/octet-stream")
}

fn reclaim_stale_update_temps(persist_root: &Path) -> Result<(), String> {
    cleanup_stale_staged_dirs(persist_root).map_err(|e| e.to_string())?;
    remove_staged_update_dir(persist_root).map_err(|e| e.to_string())?;
    let rd = fs::read_dir(persist_root).map_err(|e| {
        format!(
            "read persistent update directory {}: {e}",
            persist_root.display()
        )
    })?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("scan persistent update directory: {e}"))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(UPLOAD_TMP_PREFIX) {
            continue;
        }
        let path = entry.path();
        let em = fs::symlink_metadata(&path)
            .map_err(|e| format!("lstat stale upload temp {}: {e}", path.display()))?;
        if em.file_type().is_symlink() || !em.file_type().is_file() {
            return Err(format!(
                "refusing symlink or non-regular upload temp {}",
                path.display()
            ));
        }
        fs::remove_file(&path)
            .map_err(|e| format!("remove stale upload temp {}: {e}", path.display()))?;
    }
    Ok(())
}

fn create_upload_temp_file(persist_root: &Path) -> Result<(PathBuf, fs::File), String> {
    let seq = UPLOAD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = persist_root.join(format!("{UPLOAD_TMP_PREFIX}{}.{seq}", std::process::id()));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|e| format!("create temporary upload file: {e}"))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("fchmod temporary upload file: {e}"))?;
    Ok((path, file))
}

fn map_ota_error_to_http(err: &OtaError) -> (u16, String) {
    match err {
        OtaError::BudgetExceeded { .. } => (413, err.to_string()),
        OtaError::InsufficientSpace { .. } => (507, err.to_string()),
        OtaError::Cancelled => (409, err.to_string()),
        OtaError::InvalidZip(_)
        | OtaError::IncompleteBootBundle(_)
        | OtaError::UnsafePath(_)
        | OtaError::DuplicateAsset(_)
        | OtaError::SizeMismatch { .. }
        | OtaError::HashMismatch { .. }
        | OtaError::InvalidManifestField { .. }
        | OtaError::BoardMismatch { .. }
        | OtaError::UnsupportedSchema { .. }
        | OtaError::UntrustedKeyId(_)
        | OtaError::Crypto(_)
        | OtaError::Json(_)
        | OtaError::RollbackRejected { .. }
        | OtaError::UnverifiedClock
        | OtaError::ManifestExpired { .. }
        | OtaError::InsecureUrl(_)
        | OtaError::EmptyAssets => (400, err.to_string()),
        OtaError::Transport(_) | OtaError::Io(_) => (500, err.to_string()),
    }
}
