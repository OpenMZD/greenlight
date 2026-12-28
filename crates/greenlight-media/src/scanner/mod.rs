//! Zero-Brick Removable USB Mass-Storage Scanner & Mount Watcher.
//!
//! Safety & Embedded CMU Invariants:
//! - Strictly rejects all internal flash / eMMC / NOR / NAND / UBI / pseudo-FS mounts
//!   (`/dev/mtd*`, `/dev/mmcblk*`, `/dev/ubi*`, `/dev/loop*`, `/dev/dm-*`, `jffs2`, `ubifs`, etc.).
//! - Only accepts removable SCSI/USB block devices (`/dev/sd[a-z][0-9]*`) mounted under an
//!   allowlisted mount prefix (`/mnt/usb*`, `/media`, `/run/media`) with removable filesystems.
//! - Defends against symlink escapes, FIFOs/device-node DoS, and cross-mount TOCTOU races using
//!   `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` + `fstat` (`S_IFREG`) + `st_dev` verification on Unix.
//! - Strictly bounded traversal (`max_depth`, `max_dirs_visited`, `max_tracks`, `max_file_bytes`)
//!   with deterministic ordering for 1 GiB embedded RAM safety.

mod mounts;
mod secure_open;

pub use mounts::{
    DEFAULT_ALLOWED_MOUNT_PREFIXES, MAX_DEPTH_HARD_CAP, MAX_DIRS_HARD_CAP, MAX_ENTRIES_PER_DIR,
    MAX_FILE_BYTES_HARD_CAP, MAX_MOUNT_LINES, MAX_PROC_MOUNTS_BYTES, MAX_TRACKS_HARD_CAP,
    MountDelta, MountEntry, OpenRejectReason, ScanReport, ScannerConfig, UsbMountWatcher,
    is_forbidden_internal_device, is_safe_removable_usb_mount, parse_proc_mounts,
};
pub use secure_open::{open_audio_file_within_config, open_file_nofollow_regular};

use crate::metadata::{AudioFormat, TrackMetadata, parse_metadata_from_reader};
use mounts::path_has_parent_traversal;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use secure_open::verify_dir_nofollow;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// OS junk directories skipped automatically on removable drives.
const IGNORED_DIR_NAMES: &[&str] = &[
    "System Volume Information",
    "$RECYCLE.BIN",
    "LOST.DIR",
    "lost+found",
];

fn should_skip_name(name: &str) -> bool {
    name.starts_with('.')
        || IGNORED_DIR_NAMES
            .iter()
            .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

struct ScanLimits {
    max_depth: usize,
    max_dirs: usize,
    max_tracks: usize,
    max_file_bytes: u64,
    root_dev: Option<u64>,
}

fn validate_scan_root(root: &Path, cfg: &ScannerConfig) -> io::Result<Option<u64>> {
    if path_has_parent_traversal(root) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mount root must not contain '..' components",
        ));
    }
    if cfg.enforce_allowed_prefixes {
        let matched_prefix = cfg
            .allowed_mount_prefixes
            .iter()
            .filter(|p| p.is_absolute() && !path_has_parent_traversal(p))
            .find(|prefix| root.starts_with(prefix))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "mount root is outside allowed removable USB mount prefixes",
                )
            })?;

        // Defend against intermediate symlinks beneath the allowed mount prefix
        // (e.g. `/mnt/usb/symlink_escape/subdir` resolving onto internal flash).
        if let Ok(rel) = root.strip_prefix(matched_prefix) {
            let mut cur = matched_prefix.to_path_buf();
            for comp in rel.components() {
                cur.push(comp);
                let step_meta = fs::symlink_metadata(&cur)?;
                if step_meta.file_type().is_symlink() || !step_meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "mount root traverses a symlink beneath allowed prefix",
                    ));
                }
            }
        }
    }

    let root_meta = fs::symlink_metadata(root)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mount root must be a real directory (not a symlink)",
        ));
    }

    #[cfg(unix)]
    if cfg.require_distinct_mount_dev {
        let Some(parent) = root.parent() else {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "mount root cannot be filesystem root '/'",
            ));
        };
        let parent_meta = fs::symlink_metadata(parent)?;
        if root_meta.dev() == parent_meta.dev() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "mount root shares st_dev with parent directory (not a distinct USB mount)",
            ));
        }
    }

    #[cfg(unix)]
    {
        Ok(Some(root_meta.dev()))
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

fn verify_dir_for_scan(dir_path: &Path, root_dev: Option<u64>, report: &mut ScanReport) -> bool {
    #[cfg(unix)]
    if let Some(expected_dev) = root_dev {
        match verify_dir_nofollow(dir_path, expected_dev) {
            Ok(Ok(())) => return true,
            Ok(Err(OpenRejectReason::Symlink)) => report.skipped_symlinks += 1,
            Ok(Err(OpenRejectReason::CrossDevice)) => report.skipped_cross_device += 1,
            Ok(Err(
                OpenRejectReason::NonRegular
                | OpenRejectReason::Empty
                | OpenRejectReason::Oversized,
            )) => report.skipped_non_regular += 1,
            Err(_) => report.parse_errors += 1,
        }
        return false;
    }
    #[cfg(not(unix))]
    let _ = (dir_path, root_dev, report);
    true
}

/// Collect & sort directory entries deterministically with a strict per-directory cap
/// so a single flat directory with 100k junk files cannot OOM the 1 GiB CMU.
fn collect_sorted_dir_entries(
    dir_path: &Path,
    report: &mut ScanReport,
) -> Option<Vec<(String, PathBuf)>> {
    let read_dir = match fs::read_dir(dir_path) {
        Ok(rd) => rd,
        Err(_) => {
            report.parse_errors += 1;
            return None;
        }
    };

    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for entry_res in read_dir {
        if entries.len() >= MAX_ENTRIES_PER_DIR {
            report.truncated = true;
            break;
        }
        let Ok(entry) = entry_res else {
            report.parse_errors += 1;
            continue;
        };
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if should_skip_name(name) {
            continue;
        }
        entries.push((name.to_owned(), entry.path()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Some(entries)
}

/// Returns `false` if `max_tracks` was reached and the caller should stop processing the directory.
fn scan_dir_entry(
    path: PathBuf,
    depth: usize,
    limits: &ScanLimits,
    queue: &mut VecDeque<(PathBuf, usize)>,
    report: &mut ScanReport,
) -> bool {
    let Ok(lmeta) = fs::symlink_metadata(&path) else {
        report.parse_errors += 1;
        return true;
    };
    let ftype = lmeta.file_type();
    if ftype.is_symlink() {
        report.skipped_symlinks += 1;
        return true;
    }

    #[cfg(unix)]
    if let Some(expected_dev) = limits.root_dev
        && lmeta.dev() != expected_dev
    {
        report.skipped_cross_device += 1;
        return true;
    }

    if ftype.is_dir() {
        if depth < limits.max_depth && report.dirs_visited + queue.len() < limits.max_dirs {
            queue.push_back((path, depth + 1));
        } else {
            report.truncated = true;
        }
        return true;
    }

    if !ftype.is_file() {
        report.skipped_non_regular += 1;
        return true;
    }

    if AudioFormat::from_extension(&path).is_none() {
        return true;
    }

    if report.tracks.len() >= limits.max_tracks {
        report.truncated = true;
        return false;
    }

    report.files_inspected += 1;
    match open_file_nofollow_regular(&path, limits.root_dev, limits.max_file_bytes) {
        Ok(Ok((mut file, file_len))) => {
            match parse_metadata_from_reader(&mut file, &path, file_len) {
                Ok(track) => report.tracks.push(track),
                Err(_) => report.parse_errors += 1,
            }
        }
        Ok(Err(OpenRejectReason::Symlink)) => report.skipped_symlinks += 1,
        Ok(Err(OpenRejectReason::NonRegular)) => report.skipped_non_regular += 1,
        Ok(Err(OpenRejectReason::CrossDevice)) => report.skipped_cross_device += 1,
        Ok(Err(OpenRejectReason::Empty)) => report.skipped_empty += 1,
        Ok(Err(OpenRejectReason::Oversized)) => report.skipped_oversized += 1,
        Err(_) => report.parse_errors += 1,
    }
    true
}

/// Deterministic presentation order: Album -> Track Number -> Title -> File Name -> Path.
fn sort_tracks_deterministic(tracks: &mut [TrackMetadata]) {
    tracks.sort_by(|a, b| {
        a.album
            .to_ascii_lowercase()
            .cmp(&b.album.to_ascii_lowercase())
            .then_with(|| {
                a.track_number
                    .unwrap_or(u16::MAX)
                    .cmp(&b.track_number.unwrap_or(u16::MAX))
            })
            .then_with(|| {
                a.title
                    .to_ascii_lowercase()
                    .cmp(&b.title.to_ascii_lowercase())
            })
            .then_with(|| {
                a.file_name
                    .to_ascii_lowercase()
                    .cmp(&b.file_name.to_ascii_lowercase())
            })
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// Perform a bounded, symlink-safe, read-only traversal of a mounted USB root and parse
/// sanitized metadata for all discovered WAV / FLAC / MP3 audio tracks.
pub fn scan_mount_root(root: &Path, cfg: &ScannerConfig) -> io::Result<ScanReport> {
    let root_dev = validate_scan_root(root, cfg)?;
    let limits = ScanLimits {
        max_depth: cfg.effective_max_depth(),
        max_dirs: cfg.effective_max_dirs(),
        max_tracks: cfg.effective_max_tracks(),
        max_file_bytes: cfg.effective_max_file_bytes(),
        root_dev,
    };

    let mut report = ScanReport {
        mount_root: root.to_path_buf(),
        tracks: Vec::new(),
        dirs_visited: 0,
        files_inspected: 0,
        skipped_symlinks: 0,
        skipped_non_regular: 0,
        skipped_cross_device: 0,
        skipped_empty: 0,
        skipped_oversized: 0,
        parse_errors: 0,
        truncated: false,
    };

    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));

    while let Some((dir_path, depth)) = queue.pop_front() {
        if report.dirs_visited >= limits.max_dirs || report.tracks.len() >= limits.max_tracks {
            report.truncated = true;
            break;
        }
        if !verify_dir_for_scan(&dir_path, limits.root_dev, &mut report) {
            continue;
        }
        report.dirs_visited += 1;

        let Some(entries) = collect_sorted_dir_entries(&dir_path, &mut report) else {
            continue;
        };
        for (_name, path) in entries {
            if !scan_dir_entry(path, depth, &limits, &mut queue, &mut report) {
                break;
            }
        }
    }

    sort_tracks_deterministic(&mut report.tracks);
    Ok(report)
}
