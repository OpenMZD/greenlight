// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded `<= 2 KiB` `summary.json` generator embedded in every RAM diagnostic log bundle.

use super::LogBundleError;
use serde::Serialize;

/// Strict upper bound on `summary.json` embedded in every RAM log bundle (2 KiB).
pub const MAX_SUMMARY_JSON_BYTES: usize = 2048;

pub(super) struct SummaryParams<'a> {
    pub(super) created_epoch_s: u64,
    pub(super) device_id: Option<&'a str>,
    pub(super) os_version: &'a str,
    pub(super) privacy_scrubbed: bool,
    pub(super) crash_files: &'a [String],
    pub(super) has_shutdown_tail: bool,
    pub(super) log_file_count: usize,
    pub(super) raw_bytes: usize,
}

#[derive(Debug, Serialize)]
struct BundleSummary<'a> {
    schema: u32,
    created_epoch_s: u64,
    device_id: Option<&'a str>,
    os_version: &'a str,
    privacy_scrubbed: bool,
    crash_count: usize,
    crash_files: Vec<String>,
    has_shutdown_tail: bool,
    log_file_count: usize,
    raw_bytes: usize,
}

pub(super) fn build_bounded_summary_json(
    params: &SummaryParams<'_>,
) -> Result<Vec<u8>, LogBundleError> {
    let mut summary = BundleSummary {
        schema: 1,
        created_epoch_s: params.created_epoch_s,
        device_id: params.device_id,
        os_version: params.os_version,
        privacy_scrubbed: params.privacy_scrubbed,
        crash_count: params.crash_files.len(),
        crash_files: params.crash_files.to_vec(),
        has_shutdown_tail: params.has_shutdown_tail,
        log_file_count: params.log_file_count,
        raw_bytes: params.raw_bytes,
    };
    loop {
        let mut bytes = serde_json::to_vec(&summary)
            .map_err(|e| LogBundleError::Bundle(format!("serialize summary.json: {e}")))?;
        bytes.push(b'\n');
        if bytes.len() <= MAX_SUMMARY_JSON_BYTES {
            return Ok(bytes);
        }
        if summary.crash_files.pop().is_none() {
            return Err(LogBundleError::Bundle(format!(
                "summary.json exceeds {MAX_SUMMARY_JSON_BYTES} byte cap"
            )));
        }
    }
}
