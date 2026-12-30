// SPDX-License-Identifier: GPL-3.0-or-later
//! Sanitized RAM-to-`.tar.gz` drive log bundling, bounded away-from-home `p4` queueing,
//! and pure-Rust HTTP/HTTPS log upload (`ureq 3` + `rustls`).

mod bundler;
mod cmd;
mod privacy;
mod queue;
mod redact;
mod summary;
mod tar_gz;
mod upload;

pub use bundler::{
    BuiltLogBundle, DEFAULT_CMD_TIMEOUT_MS, DEFAULT_GUEST_LOG_DIR, DEFAULT_PER_FILE_TAIL_BYTES,
    DEFAULT_RAM_LOG_DIR, DEFAULT_SHUTDOWN_TAIL_DIR, LogBundleSources, RAM_DIAG_EXTRA_FILES,
    RAM_LOG_ALLOWLIST_STEMS, SHUTDOWN_TAIL_ALLOWLIST, build_ram_log_bundle,
    build_ram_log_bundle_cancelable, cleanup_shutdown_tail_after_upload,
};
pub use privacy::{PrivacyScrubConfig, hash_mac_address, scrub_public_log_bytes};
pub use queue::{
    DEFAULT_DIAG_QUEUE_DIR, DEFAULT_MAX_QUEUE_TOTAL_BYTES, DEFAULT_MAX_QUEUED_BUNDLES,
    DEFAULT_MIN_QUEUE_FREE_BYTES, DiagQueue, DiagQueueConfig, DiagQueueGate, QueueEnqueueResult,
    QueuedBundle, validate_bundle_filename,
};
pub use redact::redact_log_bytes;
pub use summary::MAX_SUMMARY_JSON_BYTES;
pub use tar_gz::{
    ArchiveEntry, DEFAULT_MAX_BUNDLE_COMPRESSED_BYTES, build_bounded_tar_gz, encode_ustar_gz,
};
pub use upload::{
    DEFAULT_UPLOAD_CONNECT_TIMEOUT_SECS, DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS, HttpLogUploader,
    HttpUploadConfig, LogUploader, MAX_UPLOAD_TOTAL_TIMEOUT_SECS, MockLogUploader, UploadMethod,
    UploadReceipt, build_s3_object_url, build_target_url, format_s3_bundle_filename,
    is_resolved_upload_ipv4_allowed, load_pem_root_certs,
};

use std::fmt;

/// Errors produced by drive log bundling, away-from-home queueing, or HTTP upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogBundleError {
    Bundle(String),
    QueueBlocked(String),
    QueuePolicy(String),
    InsufficientFreeSpace {
        available_bytes: u64,
        required_bytes: u64,
    },
    Upload(String),
    Cancelled,
    Io(String),
}

impl fmt::Display for LogBundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bundle(s) => write!(f, "log bundle error: {s}"),
            Self::QueueBlocked(s) => write!(f, "diag queue blocked: {s}"),
            Self::QueuePolicy(s) => write!(f, "diag queue policy violation: {s}"),
            Self::InsufficientFreeSpace {
                available_bytes,
                required_bytes,
            } => write!(
                f,
                "insufficient free space for diag queue ({available_bytes} < {required_bytes} bytes)"
            ),
            Self::Upload(s) => write!(f, "log upload failed: {s}"),
            Self::Cancelled => write!(f, "log upload cancelled"),
            Self::Io(s) => write!(f, "log I/O error: {s}"),
        }
    }
}

impl std::error::Error for LogBundleError {}

/// Outcome of a parked drive log sync pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveLogSyncOutcome {
    pub live_uploaded: bool,
    pub queued_offline: bool,
    pub queued_bundles_flushed: usize,
    pub shutdown_tail_files_cleaned: usize,
}

/// High-level parked drive log sync enforcing the zero-eMMC-write home-upload invariant:
/// - Builds the sanitized `.tar.gz` strictly in RAM.
/// - When `uploader` is `Some`, streams directly from RAM with ZERO eMMC writes; only AFTER
///   confirmed HTTP 2xx cleans up `last-shutdown/` and flushes any queued away-from-home bundles.
/// - When `uploader` is `None` (away-from-home Wi-Fi miss), queues the RAM bundle onto `p4`
///   strictly behind `gate` (`p4_rw_ready && !live_usb`) without touching `last-shutdown/`.
pub fn sync_drive_logs_on_park(
    sources: &LogBundleSources,
    queue: &DiagQueue,
    gate: DiagQueueGate,
    upload_url: &str,
    bearer_token: Option<&str>,
    uploader: Option<&mut dyn LogUploader>,
) -> Result<DriveLogSyncOutcome, LogBundleError> {
    let bundle = build_ram_log_bundle(sources)?;

    let Some(up) = uploader else {
        let _ = queue.enqueue(gate, &bundle.filename, &bundle.gz_bytes)?;
        return Ok(DriveLogSyncOutcome {
            live_uploaded: false,
            queued_offline: true,
            queued_bundles_flushed: 0,
            shutdown_tail_files_cleaned: 0,
        });
    };

    // Home upload streams straight from RAM (ZERO eMMC writes when at home!).
    up.upload_bundle(upload_url, &bundle.filename, &bundle.gz_bytes, bearer_token)?;

    // Strictly AFTER confirmed HTTP 2xx: prune uploaded previous-shutdown tail.
    let cleaned = cleanup_shutdown_tail_after_upload(
        &sources.shutdown_tail_dir,
        &bundle.included_shutdown_tail,
        gate.live_usb,
    )?;

    // Drain any previously queued away-from-home bundles, deleting each ONLY after its own 2xx.
    let mut flushed = 0usize;
    for item in queue.list_queued()? {
        let Ok(bytes) = queue.read_bundle(&item.filename) else {
            continue;
        };
        if up
            .upload_bundle(upload_url, &item.filename, &bytes, bearer_token)
            .is_ok()
        {
            let _ = queue.remove_confirmed(gate, &item.filename);
            flushed += 1;
        } else {
            break;
        }
    }

    Ok(DriveLogSyncOutcome {
        live_uploaded: true,
        queued_offline: false,
        queued_bundles_flushed: flushed,
        shutdown_tail_files_cleaned: cleaned,
    })
}
