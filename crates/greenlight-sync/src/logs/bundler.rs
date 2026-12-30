// SPDX-License-Identifier: GPL-3.0-or-later
//! RAM-only sanitized drive log bundler collecting allowlisted `/tmp/*.log`, crash dumps,
//! guest logs, bounded live command snapshots, and previous ACC-OFF shutdown tail into an
//! in-memory `.tar.gz` with ZERO eMMC writes.

use super::LogBundleError;
use super::cmd::run_bounded_cmd;
use super::privacy::{
    PrivacyScrubConfig, SummaryParams, build_bounded_summary_json, scrub_public_log_bytes,
};
use super::tar_gz::{ArchiveEntry, DEFAULT_MAX_BUNDLE_COMPRESSED_BYTES, build_bounded_tar_gz};
use super::upload::format_s3_bundle_filename;
use crate::config::DevSyncConfig;
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Default RAM log directory (`/tmp`).
pub const DEFAULT_RAM_LOG_DIR: &str = "/tmp";

/// Default Guest log directory (`/tmp/mzd-guest-logs`).
pub const DEFAULT_GUEST_LOG_DIR: &str = "/tmp/mzd-guest-logs";

/// Default previous ACC-OFF shutdown tail directory on `p4` persist.
pub const DEFAULT_SHUTDOWN_TAIL_DIR: &str = "/mnt/p3-persist/diag-tail/last-shutdown";

/// Default per-file tail capture cap (256 KiB).
pub const DEFAULT_PER_FILE_TAIL_BYTES: usize = 256 * 1024;

/// Default timeout per live diagnostic snapshot command (2 s).
pub const DEFAULT_CMD_TIMEOUT_MS: u64 = 2_000;

/// Strict allowlist of always-on RAM log stems in `/tmp` (both `<stem>.log` and `<stem>.log.prev`).
pub const RAM_LOG_ALLOWLIST_STEMS: &[&str] = &[
    "init",
    "boot-stages",
    "mzdd",
    "mzd-guest",
    "cprxd",
    "v4l2_cam",
    "vpu-daemon",
    "hostapd",
    "udhcpd",
    "dbus",
    "bluetoothd",
    "bt-addr",
    "boot-settle",
    "drive-diag",
];

/// Additional `MZD_DRIVE_DIAG` telemetry and heavy diagnostic files in `/tmp` for full USB parity.
pub const RAM_DIAG_EXTRA_FILES: &[&str] = &[
    "telemetry.jsonl",
    "wifi-1hz.jsonl",
    "drive-diag-adv7180.log",
    "drive-diag-heavy-cam.txt",
    "drive-diag-heavy-hw.txt",
    "drive-diag-wlcore-post90.txt",
];

/// Strict allowlist of previous ACC-OFF shutdown tail files (mirrors Layer-1 `lib-diag-stage.sh`).
pub const SHUTDOWN_TAIL_ALLOWLIST: &[&str] = &[
    "meta.txt",
    "mzdd-flight-recorder.txt",
    "mzdd.log",
    "mzd-guest.log",
    "cprxd.log",
    "dmesg.txt",
];

const MAX_CRASH_FILES: usize = 16;
const MAX_GUEST_LOG_FILES: usize = 32;
const FORBIDDEN_GUEST_FILENAME_SUBSTRS: &[&str] = &[
    "key",
    "psk",
    "token",
    "secret",
    "password",
    "passphrase",
    "dev-sync",
    "homekit",
    "shadow",
    "passwd",
];

static BUNDLE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Configurable source roots and bounds for building an in-RAM drive log bundle.
#[derive(Debug, Clone)]
pub struct LogBundleSources {
    pub tmp_dir: PathBuf,
    pub guest_logs_dir: PathBuf,
    pub shutdown_tail_dir: PathBuf,
    pub run_live_commands: bool,
    pub max_compressed_bytes: usize,
    pub per_file_tail_bytes: usize,
    pub cmd_timeout: Duration,
    /// On-car public-upload privacy scrubber configuration (default enabled).
    pub privacy: PrivacyScrubConfig,
    /// Optional anonymous persistent UUIDv4 `device_id` recorded in `summary.json`.
    pub device_id: Option<String>,
    /// Greenlight OS version string recorded in `summary.json` and S3 bundle filename.
    pub os_version: String,
}

impl Default for LogBundleSources {
    fn default() -> Self {
        Self {
            tmp_dir: PathBuf::from(DEFAULT_RAM_LOG_DIR),
            guest_logs_dir: PathBuf::from(DEFAULT_GUEST_LOG_DIR),
            shutdown_tail_dir: PathBuf::from(DEFAULT_SHUTDOWN_TAIL_DIR),
            run_live_commands: true,
            max_compressed_bytes: DEFAULT_MAX_BUNDLE_COMPRESSED_BYTES,
            per_file_tail_bytes: DEFAULT_PER_FILE_TAIL_BYTES,
            cmd_timeout: Duration::from_millis(DEFAULT_CMD_TIMEOUT_MS),
            privacy: PrivacyScrubConfig::default(),
            device_id: None,
            os_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

impl LogBundleSources {
    /// Build [`LogBundleSources`] pre-populated with `cfg`'s saved Wi-Fi SSIDs, anonymous
    /// `device_id`, and privacy scrubber toggle.
    pub fn from_dev_sync_config(cfg: &DevSyncConfig, for_public_upload: bool) -> Self {
        let known_ssids = cfg
            .effective_networks()
            .into_iter()
            .map(|n| n.ssid)
            .collect();
        let mac_hash_salt = cfg
            .device_id
            .clone()
            .unwrap_or_else(|| "greenlight-anon".to_string());
        Self {
            privacy: PrivacyScrubConfig {
                enabled: if for_public_upload {
                    cfg.scrub_public_uploads()
                } else {
                    false
                },
                known_ssids,
                mac_hash_salt,
            },
            device_id: cfg.device_id.clone(),
            ..Self::default()
        }
    }
}

/// Completed in-RAM `.tar.gz` drive log bundle ready for direct HTTP upload or away-from-home queueing.
#[derive(Debug, Clone)]
pub struct BuiltLogBundle {
    pub filename: String,
    pub gz_bytes: Vec<u8>,
    pub included_files: Vec<String>,
    pub included_shutdown_tail: Vec<String>,
    pub raw_bytes: usize,
}

#[derive(Debug, Serialize)]
struct BundleMeta {
    schema: u32,
    created_epoch_s: u64,
    redacted: bool,
    privacy_scrubbed: bool,
    included_shutdown_tail: Vec<String>,
    command_notes: Vec<String>,
}

/// Build a sanitized `.tar.gz` drive log bundle strictly in RAM (ZERO eMMC writes).
pub fn build_ram_log_bundle(sources: &LogBundleSources) -> Result<BuiltLogBundle, LogBundleError> {
    let now_epoch = current_epoch_secs();
    let mut entries: Vec<ArchiveEntry> = Vec::new();
    let mut raw_bytes = 0usize;

    // 1. High-priority crash reports in `/tmp/crash-*.txt`
    let crash_files = collect_crash_files(sources, now_epoch, &mut entries, &mut raw_bytes);

    // 2. Previous ACC-OFF shutdown tail in `/mnt/p3-persist/diag-tail/last-shutdown/`
    let included_shutdown_tail =
        collect_shutdown_tail(sources, now_epoch, &mut entries, &mut raw_bytes);

    // 3. Always-on RAM logs (`/tmp/<stem>.log` + `<stem>.log.prev`)
    collect_allowlisted_ram_logs(sources, now_epoch, &mut entries, &mut raw_bytes);

    // 4. Guest structured logs (`/tmp/mzd-guest-logs/*`)
    collect_guest_logs(sources, now_epoch, &mut entries, &mut raw_bytes);

    // 5. Optional bounded live command snapshots (`dmesg`, `mzdctl ...`)
    let mut command_notes = Vec::new();
    if sources.run_live_commands {
        collect_live_snapshots(
            sources,
            now_epoch,
            &mut entries,
            &mut raw_bytes,
            &mut command_notes,
        );
    }

    let log_file_count = entries.len();

    // 6. Compact <= 2 KiB `summary.json` (priority 0: always retained first)
    let summary_bytes = build_bounded_summary_json(&SummaryParams {
        created_epoch_s: now_epoch,
        device_id: sources.device_id.as_deref(),
        os_version: &sources.os_version,
        privacy_scrubbed: sources.privacy.enabled,
        crash_files: &crash_files,
        has_shutdown_tail: !included_shutdown_tail.is_empty(),
        log_file_count,
        raw_bytes,
    })?;
    raw_bytes = raw_bytes.saturating_add(summary_bytes.len());
    entries.push(ArchiveEntry {
        path: "summary.json".to_string(),
        bytes: summary_bytes,
        mtime_secs: now_epoch,
        priority: 0,
    });

    // 7. Metadata manifest (priority 0: always retained first)
    let meta = BundleMeta {
        schema: 1,
        created_epoch_s: now_epoch,
        redacted: true,
        privacy_scrubbed: sources.privacy.enabled,
        included_shutdown_tail: included_shutdown_tail.clone(),
        command_notes,
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| LogBundleError::Bundle(format!("serialize meta.json: {e}")))?;
    raw_bytes = raw_bytes.saturating_add(meta_bytes.len());
    entries.push(ArchiveEntry {
        path: "meta.json".to_string(),
        bytes: meta_bytes,
        mtime_secs: now_epoch,
        priority: 0,
    });

    let (gz_bytes, included_files) = build_bounded_tar_gz(entries, sources.max_compressed_bytes)
        .map_err(|e| LogBundleError::Bundle(format!("encode tar.gz: {e}")))?;

    let retained_tail: Vec<String> = included_shutdown_tail
        .into_iter()
        .filter(|name| {
            included_files
                .iter()
                .any(|p| p == &format!("prev-shutdown/{name}"))
        })
        .collect();

    let seq = BUNDLE_SEQ.fetch_add(1, Ordering::Relaxed);
    let filename = if sources.device_id.is_some() {
        format_s3_bundle_filename(now_epoch, &sources.os_version)
    } else {
        format!("greenlight-drive-{now_epoch}-{seq}.tar.gz")
    };
    Ok(BuiltLogBundle {
        filename,
        gz_bytes,
        included_files,
        included_shutdown_tail: retained_tail,
        raw_bytes,
    })
}

/// Unlink ONLY the exact allowlisted regular non-symlink shutdown tail files that were
/// confirmed uploaded to the server, then prune `last-shutdown/` if empty.
///
/// Enforces the Live-USB zero-write guard so Try mode never mutates internal eMMC.
pub fn cleanup_shutdown_tail_after_upload(
    shutdown_tail_dir: &Path,
    uploaded_names: &[String],
    live_usb: bool,
) -> Result<usize, LogBundleError> {
    if live_usb || uploaded_names.is_empty() {
        return Ok(0);
    }
    if !is_real_non_symlink_dir(shutdown_tail_dir) {
        return Ok(0);
    }
    if let Some(parent) = shutdown_tail_dir.parent()
        && !parent.as_os_str().is_empty()
        && !is_real_non_symlink_dir(parent)
    {
        return Ok(0);
    }

    let mut removed = 0usize;
    for name in uploaded_names {
        if !SHUTDOWN_TAIL_ALLOWLIST.contains(&name.as_str()) {
            continue;
        }
        let target = shutdown_tail_dir.join(name);
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.file_type().is_file()
            && !meta.file_type().is_symlink()
            && fs::remove_file(&target).is_ok()
        {
            removed += 1;
        }
    }
    let _ = fs::remove_dir(shutdown_tail_dir);
    Ok(removed)
}

fn collect_allowlisted_ram_logs(
    sources: &LogBundleSources,
    mtime: u64,
    entries: &mut Vec<ArchiveEntry>,
    raw_bytes: &mut usize,
) {
    if !is_real_non_symlink_dir(&sources.tmp_dir) {
        return;
    }
    for &stem in RAM_LOG_ALLOWLIST_STEMS {
        let priority = if matches!(
            stem,
            "mzdd" | "mzd-guest" | "cprxd" | "init" | "boot-stages"
        ) {
            2
        } else {
            3
        };
        for suffix in [".log", ".log.prev"] {
            let fname = format!("{stem}{suffix}");
            let path = sources.tmp_dir.join(&fname);
            if let Ok(Some(bytes)) =
                read_scrubbed_tail(&path, sources.per_file_tail_bytes, &sources.privacy)
            {
                *raw_bytes = raw_bytes.saturating_add(bytes.len());
                entries.push(ArchiveEntry {
                    path: format!("logs/{fname}"),
                    bytes,
                    mtime_secs: mtime,
                    priority: if suffix == ".log" {
                        priority
                    } else {
                        priority + 1
                    },
                });
            }
        }
    }
    for &extra in RAM_DIAG_EXTRA_FILES {
        let path = sources.tmp_dir.join(extra);
        if let Ok(Some(bytes)) =
            read_scrubbed_tail(&path, sources.per_file_tail_bytes, &sources.privacy)
        {
            *raw_bytes = raw_bytes.saturating_add(bytes.len());
            entries.push(ArchiveEntry {
                path: format!("logs/{extra}"),
                bytes,
                mtime_secs: mtime,
                priority: if extra == "telemetry.jsonl" { 2 } else { 3 },
            });
        }
    }
}

fn collect_crash_files(
    sources: &LogBundleSources,
    mtime: u64,
    entries: &mut Vec<ArchiveEntry>,
    raw_bytes: &mut usize,
) -> Vec<String> {
    let mut collected = Vec::new();
    if !is_real_non_symlink_dir(&sources.tmp_dir) {
        return collected;
    }
    let Ok(rd) = fs::read_dir(&sources.tmp_dir) else {
        return collected;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|ent| ent.file_name().to_str().map(str::to_string))
        .filter(|name| is_safe_crash_filename(name))
        .collect();
    names.sort();
    names.truncate(MAX_CRASH_FILES);

    for name in names {
        let path = sources.tmp_dir.join(&name);
        if let Ok(Some(bytes)) =
            read_scrubbed_tail(&path, sources.per_file_tail_bytes, &sources.privacy)
        {
            *raw_bytes = raw_bytes.saturating_add(bytes.len());
            entries.push(ArchiveEntry {
                path: format!("logs/{name}"),
                bytes,
                mtime_secs: mtime,
                priority: 1,
            });
            collected.push(name);
        }
    }
    collected
}

fn collect_guest_logs(
    sources: &LogBundleSources,
    mtime: u64,
    entries: &mut Vec<ArchiveEntry>,
    raw_bytes: &mut usize,
) {
    if !is_real_non_symlink_dir(&sources.guest_logs_dir) {
        return;
    }
    let Ok(rd) = fs::read_dir(&sources.guest_logs_dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|ent| ent.file_name().to_str().map(str::to_string))
        .filter(|name| is_safe_guest_log_filename(name))
        .collect();
    names.sort();
    names.truncate(MAX_GUEST_LOG_FILES);

    for name in names {
        let path = sources.guest_logs_dir.join(&name);
        if let Ok(Some(bytes)) =
            read_scrubbed_tail(&path, sources.per_file_tail_bytes, &sources.privacy)
        {
            *raw_bytes = raw_bytes.saturating_add(bytes.len());
            entries.push(ArchiveEntry {
                path: format!("logs/guest/{name}"),
                bytes,
                mtime_secs: mtime,
                priority: 4,
            });
        }
    }
}

fn collect_shutdown_tail(
    sources: &LogBundleSources,
    mtime: u64,
    entries: &mut Vec<ArchiveEntry>,
    raw_bytes: &mut usize,
) -> Vec<String> {
    let mut included = Vec::new();
    if !is_real_non_symlink_dir(&sources.shutdown_tail_dir) {
        return included;
    }
    if let Some(parent) = sources.shutdown_tail_dir.parent()
        && !parent.as_os_str().is_empty()
        && !is_real_non_symlink_dir(parent)
    {
        return included;
    }
    for &name in SHUTDOWN_TAIL_ALLOWLIST {
        let path = sources.shutdown_tail_dir.join(name);
        if let Ok(Some(bytes)) =
            read_scrubbed_tail(&path, sources.per_file_tail_bytes, &sources.privacy)
        {
            *raw_bytes = raw_bytes.saturating_add(bytes.len());
            entries.push(ArchiveEntry {
                path: format!("prev-shutdown/{name}"),
                bytes,
                mtime_secs: mtime,
                priority: 1,
            });
            included.push(name.to_string());
        }
    }
    included
}

fn collect_live_snapshots(
    sources: &LogBundleSources,
    mtime: u64,
    entries: &mut Vec<ArchiveEntry>,
    raw_bytes: &mut usize,
    notes: &mut Vec<String>,
) {
    let cmds: &[(&str, &str, &[&str])] = &[
        ("snapshots/dmesg.txt", "dmesg", &[]),
        ("snapshots/mzdctl-diag.txt", "mzdctl", &["diag"]),
        ("snapshots/mzdctl-status.txt", "mzdctl", &["status"]),
        ("snapshots/mzdctl-bt-info.txt", "mzdctl", &["bt", "info"]),
    ];
    for &(rel_path, prog, args) in cmds {
        match run_bounded_cmd(prog, args, sources.cmd_timeout, sources.per_file_tail_bytes) {
            Ok(out) if !out.is_empty() => {
                let scrubbed = scrub_public_log_bytes(&out, &sources.privacy);
                *raw_bytes = raw_bytes.saturating_add(scrubbed.len());
                entries.push(ArchiveEntry {
                    path: rel_path.to_string(),
                    bytes: scrubbed,
                    mtime_secs: mtime,
                    priority: 3,
                });
            }
            Ok(_) => notes.push(format!("{prog} {}: empty output", args.join(" "))),
            Err(reason) => notes.push(format!("{prog} {}: {reason}", args.join(" "))),
        }
    }
}

fn read_scrubbed_tail(
    path: &Path,
    max_bytes: usize,
    privacy: &PrivacyScrubConfig,
) -> io::Result<Option<Vec<u8>>> {
    let mut f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = f.metadata()?;
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let len = meta.len();
    if len == 0 {
        return Ok(None);
    }
    let cap = max_bytes as u64;
    if len > cap {
        f.seek(SeekFrom::End(-(cap as i64)))?;
    }
    let mut raw = Vec::with_capacity(len.min(cap) as usize);
    f.take(cap).read_to_end(&mut raw)?;
    Ok(Some(scrub_public_log_bytes(&raw, privacy)))
}

fn is_real_non_symlink_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_safe_crash_filename(name: &str) -> bool {
    name.starts_with("crash-")
        && name.ends_with(".txt")
        && name.len() <= 96
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_safe_guest_log_filename(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('.')
        || name.len() > 96
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    !FORBIDDEN_GUEST_FILENAME_SUBSTRS
        .iter()
        .any(|bad| lower.contains(bad))
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
