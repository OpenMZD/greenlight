// SPDX-License-Identifier: GPL-3.0-or-later
//! Stage 2 boot-error dismissal (`POST /api/clear-boot-error`) and streaming single-file `.mzd`
//! Two-Stage update staging (`POST /api/update`) handlers for the parked Kodo Companion micro-HTTP
//! server.

use super::ServerState;
use super::api::{refresh_non_companion_fields_from_disk, send_json_error, send_state_json};
use super::http::{HttpRequestHead, ReadReqError, stream_body_to_writer, write_response};
use crate::ota::{
    MAX_STAGED_UPDATE_MZD_BYTES, MZD_ZIP_MAGIC, OtaError, check_staged_update_free_space,
    clear_last_boot_error, commit_staged_mzd_temp_file, create_staged_mzd_temp_file,
    reclaim_stale_staged_updates, remove_staged_update_file, required_p4_free_bytes_for_mzd,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Overall streaming deadline for up to 64 MiB `.mzd` uploads over 2.4 GHz CarPlay SoftAP.
const UPDATE_UPLOAD_DEADLINE: Duration = Duration::from_secs(180);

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
    armed: bool,
}

impl Drop for UploadTempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Streaming writer that rejects non-`PK\x03\x04` uploads on the first 4 bytes before writing
/// bogus multi-megabyte payloads to `p4` eMMC.
struct MzdMagicWriter<W> {
    inner: W,
    verified: usize,
    bad_magic: bool,
}

impl<W> MzdMagicWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            verified: 0,
            bad_magic: false,
        }
    }
}

impl<W: Write> Write for MzdMagicWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.verified < MZD_ZIP_MAGIC.len() {
            for (offset, &b) in buf
                .iter()
                .take(MZD_ZIP_MAGIC.len() - self.verified)
                .enumerate()
            {
                if b != MZD_ZIP_MAGIC[self.verified + offset] {
                    self.bad_magic = true;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "file is not a valid .mzd bundle (bad header magic)",
                    ));
                }
            }
        }
        let n = self.inner.write(buf)?;
        self.verified = self.verified.saturating_add(n).min(MZD_ZIP_MAGIC.len());
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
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
    if !has_update_upload_content_type(&head.headers) {
        send_json_error(
            stream,
            415,
            "Content-Type must be application/octet-stream or application/zip",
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
        send_json_error(stream, 400, "Update file is empty");
        return;
    }
    if head.content_len > MAX_STAGED_UPDATE_MZD_BYTES {
        send_json_error(stream, 413, "Update file exceeds 64 MiB limit");
        return;
    }
    if head.content_len < MZD_ZIP_MAGIC.len() as u64 {
        send_json_error(stream, 400, "Update file is not a valid .mzd bundle");
        return;
    }

    let Ok(_update_guard) = state.update_lock.try_lock() else {
        send_json_error(stream, 409, "Another system update is already in progress");
        return;
    };

    // Reclaim any interrupted temp files AND leftover staged-update.mzd strictly before measuring
    // p4 free space so prior ACC-OFF power cuts never lock out future updates.
    if let Err(e) = reclaim_stale_staged_updates(&persist_root) {
        let (status, msg) = map_ota_error_to_http(&e);
        send_json_error(stream, status, &msg);
        return;
    }

    // Enforce full upfront p4 free-space budget (`staged.mzd + estimated uncompressed OS + 32 MiB`)
    // BEFORE accepting the upload so tight EU 512 MiB p4 cars get an immediate actionable error
    // instead of failing mid-Stage-2 with ENOSPC.
    let required_free = state
        .min_update_free_bytes
        .unwrap_or_else(|| required_p4_free_bytes_for_mzd(head.content_len));
    if let Err(e) = check_staged_update_free_space(&persist_root, required_free) {
        let (status, msg) = map_ota_error_to_http(&e);
        send_json_error(stream, status, &msg);
        return;
    }

    state.mark_client_connected();

    let (tmp_path, mut tmp_file) = match create_staged_mzd_temp_file(&persist_root) {
        Ok(pair) => pair,
        Err(e) => {
            let (status, msg) = map_ota_error_to_http(&e);
            send_json_error(stream, status, &msg);
            return;
        }
    };
    let mut tmp_guard = UploadTempGuard {
        path: tmp_path.clone(),
        armed: true,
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
    let mut magic_writer = MzdMagicWriter::new(&mut tmp_file);
    if let Err(err) = stream_body_to_writer(
        stream,
        &head,
        &mut magic_writer,
        &state.cancel,
        &state.saved,
        upload_deadline,
    ) {
        if magic_writer.bad_magic {
            send_json_error(
                stream,
                400,
                &OtaError::InvalidBundle(
                    "file is not a valid .mzd bundle (bad header magic)".to_string(),
                )
                .to_string(),
            );
        } else {
            respond_upload_stream_error(stream, err);
        }
        return;
    }
    let receipt = match commit_staged_mzd_temp_file(
        &tmp_path,
        tmp_file,
        &persist_root,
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
    tmp_guard.armed = false;

    if let Err(reason) = state.check_can_install_update() {
        cleanup_staged_update(&persist_root);
        send_json_error(stream, 409, &reason);
        return;
    }
    let Some(ref trigger) = state.on_apply_staged_update else {
        cleanup_staged_update(&persist_root);
        send_json_error(stream, 409, "System update trigger is unavailable");
        return;
    };
    // Synchronous Layer-1 verification & commit trigger: only report `200 OK { rebooting: true }`
    // after the supervisor receives an honest `HalFrame::Ack(Ok)` from `mzdd`. On any rejection
    // or failure, unlink `<persist_root>/staged-update.mzd` so failed bundles never strand space.
    if let Err(err) = trigger(&receipt) {
        cleanup_staged_update(&persist_root);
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

fn cleanup_staged_update(persist_root: &Path) {
    if let Err(e) = remove_staged_update_file(persist_root) {
        eprintln!("GREENLIGHT_SYNC_OTA_WARN: failed removing staged update: {e}");
    }
}

fn respond_upload_stream_error(stream: &mut TcpStream, err: ReadReqError) {
    match err {
        ReadReqError::Cancelled => {}
        ReadReqError::StorageFull => {
            send_json_error(
                stream,
                507,
                "Not enough free space on car storage for system update. Free space by uploading or clearing diagnostics, or install via a USB drive instead.",
            );
        }
        ReadReqError::HttpStatus(408) => {
            send_json_error(stream, 408, "Upload timed out before completion");
        }
        ReadReqError::HttpStatus(400) => {
            send_json_error(stream, 400, "Connection closed before upload completed");
        }
        ReadReqError::HttpStatus(status) => {
            send_json_error(stream, status, "Failed receiving update bundle");
        }
    }
}

fn has_update_upload_content_type(headers: &BTreeMap<String, String>) -> bool {
    let Some(ct) = headers.get("content-type") else {
        return false;
    };
    let media = ct.split(';').next().unwrap_or("").trim();
    media.eq_ignore_ascii_case("application/octet-stream")
        || media.eq_ignore_ascii_case("application/zip")
}

fn map_ota_error_to_http(err: &OtaError) -> (u16, String) {
    match err {
        OtaError::BudgetExceeded { .. } => (413, err.to_string()),
        OtaError::InsufficientSpace { .. } => (507, err.to_string()),
        OtaError::Cancelled => (409, err.to_string()),
        OtaError::InvalidBundle(_) => (400, err.to_string()),
        OtaError::UnsafePath(_) | OtaError::Io(_) => (500, err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FlakyShortWriter {
        out: Vec<u8>,
        step: usize,
    }

    impl FlakyShortWriter {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                step: 0,
            }
        }
    }

    impl Write for FlakyShortWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.step += 1;
            // Alternate EINTR and 1-byte short writes to exercise write_all retries.
            if self.step % 2 == 1 {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "simulated eintr",
                ));
            }
            if buf.is_empty() {
                return Ok(0);
            }
            self.out.push(buf[0]);
            Ok(1)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn mzd_magic_writer_survives_eintr_and_short_writes_and_rejects_bad_magic() {
        let mut sink = FlakyShortWriter::new();
        let mut writer = MzdMagicWriter::new(&mut sink);
        let payload = b"PK\x03\x04valid-mzd-body";
        writer.write_all(payload).unwrap();
        writer.flush().unwrap();
        assert!(!writer.bad_magic);
        assert_eq!(writer.verified, MZD_ZIP_MAGIC.len());
        assert_eq!(sink.out, payload);

        // Bad byte at offset 0 rejects immediately before writing a single byte.
        let mut bad0_sink = FlakyShortWriter::new();
        let mut bad0 = MzdMagicWriter::new(&mut bad0_sink);
        let err0 = bad0.write_all(b"NOPE-payload").unwrap_err();
        assert_eq!(err0.kind(), io::ErrorKind::InvalidData);
        assert!(bad0.bad_magic);
        assert!(bad0_sink.out.is_empty());

        // Bad byte at offset 3 (delivered in separate chunks under short writes + EINTR) fails
        // before writing the bad chunk or remaining payload.
        let mut bad3_sink = FlakyShortWriter::new();
        let mut bad3 = MzdMagicWriter::new(&mut bad3_sink);
        bad3.write_all(b"PK").unwrap();
        let err3 = bad3.write_all(b"\x03\x99rest").unwrap_err();
        assert_eq!(err3.kind(), io::ErrorKind::InvalidData);
        assert!(bad3.bad_magic);
        assert_eq!(bad3_sink.out, b"PK");
    }
}
