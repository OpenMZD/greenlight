//! Zero-brick removable USB mount policy, `/proc/mounts` parser, and [`UsbMountWatcher`].

use crate::metadata::TrackMetadata;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

/// Hard ceiling on `/proc/mounts` bytes read into memory (256 KiB).
pub const MAX_PROC_MOUNTS_BYTES: usize = 256 * 1024;
/// Maximum lines parsed from `/proc/mounts`.
pub const MAX_MOUNT_LINES: usize = 256;
/// Hard ceiling on directory recursion depth even if caller passes a larger value.
pub const MAX_DEPTH_HARD_CAP: usize = 16;
/// Hard ceiling on directory entries collected from any single directory (1 GiB CMU OOM guard).
pub const MAX_ENTRIES_PER_DIR: usize = 4_096;
/// Hard ceiling on total directories visited in a single scan.
pub const MAX_DIRS_HARD_CAP: usize = 4_096;
/// Hard ceiling on total tracks indexed in a single scan.
pub const MAX_TRACKS_HARD_CAP: usize = 10_000;
/// Hard ceiling on individual audio file size (2 GiB).
pub const MAX_FILE_BYTES_HARD_CAP: u64 = 2 * 1024 * 1024 * 1024;

/// Default allowed removable USB mount prefixes on Mazda Gen-1 / Greenlight OS.
pub const DEFAULT_ALLOWED_MOUNT_PREFIXES: &[&str] =
    &["/mnt/usb", "/mnt/usb0", "/mnt/usb1", "/media", "/run/media"];

/// Removable USB filesystem types allowed for read-only music indexing.
const ALLOWED_USB_FS_TYPES: &[&str] = &[
    "vfat", "exfat", "ntfs", "ntfs3", "fuseblk", "ext2", "ext3", "ext4", "iso9660", "udf",
];

/// Bounded scanner configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannerConfig {
    pub allowed_mount_prefixes: Vec<PathBuf>,
    /// When `true` (production default), `scan_mount_root` and `BuiltinWavDecoder` refuse
    /// paths outside `allowed_mount_prefixes`.
    pub enforce_allowed_prefixes: bool,
    /// When `true` (production default), requires the target mount root to reside on a
    /// distinct filesystem (`st_dev != parent st_dev` on Unix) so unmounted mountpoints on
    /// rootfs are never indexed or played. Set `false` via [`ScannerConfig::for_test_root`].
    pub require_distinct_mount_dev: bool,
    pub max_depth: usize,
    pub max_dirs_visited: usize,
    pub max_tracks: usize,
    pub max_file_bytes: u64,
}

impl Default for ScannerConfig {
    fn default() -> Self {
        Self::mazda_default()
    }
}

impl ScannerConfig {
    /// Production zero-brick configuration for Mazda Gen-1 CMU removable USB ports.
    pub fn mazda_default() -> Self {
        Self {
            allowed_mount_prefixes: DEFAULT_ALLOWED_MOUNT_PREFIXES
                .iter()
                .map(PathBuf::from)
                .collect(),
            enforce_allowed_prefixes: true,
            require_distinct_mount_dev: true,
            max_depth: 8,
            max_dirs_visited: 1_024,
            max_tracks: 2_000,
            max_file_bytes: 512 * 1024 * 1024,
        }
    }

    /// Test-only configuration permitting scanning a temporary host directory while preserving
    /// all traversal caps, symlink defenses, and same-filesystem checks.
    pub fn for_test_root(root: impl Into<PathBuf>) -> Self {
        Self::for_test_roots([root.into()])
    }

    /// Test-only configuration permitting multiple temporary host roots (e.g. dual USB ports).
    pub fn for_test_roots<I, P>(roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            allowed_mount_prefixes: roots.into_iter().map(Into::into).collect(),
            enforce_allowed_prefixes: true,
            require_distinct_mount_dev: false,
            max_depth: 8,
            max_dirs_visited: 1_024,
            max_tracks: 2_000,
            max_file_bytes: 512 * 1024 * 1024,
        }
    }

    pub(super) fn effective_max_depth(&self) -> usize {
        self.max_depth.min(MAX_DEPTH_HARD_CAP)
    }

    pub(super) fn effective_max_dirs(&self) -> usize {
        self.max_dirs_visited.clamp(1, MAX_DIRS_HARD_CAP)
    }

    pub(super) fn effective_max_tracks(&self) -> usize {
        self.max_tracks.min(MAX_TRACKS_HARD_CAP)
    }

    pub(super) fn effective_max_file_bytes(&self) -> u64 {
        self.max_file_bytes.min(MAX_FILE_BYTES_HARD_CAP)
    }
}

/// One parsed entry from `/proc/mounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountEntry {
    pub device: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub read_only: bool,
}

/// Result of reconciling `/proc/mounts` against previously known removable USB mounts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MountDelta {
    pub mounted: Vec<MountEntry>,
    pub unmounted: Vec<MountEntry>,
    pub active: Vec<MountEntry>,
}

/// Summary and indexed tracks produced by [`super::scan_mount_root`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanReport {
    pub mount_root: PathBuf,
    pub tracks: Vec<TrackMetadata>,
    pub dirs_visited: usize,
    pub files_inspected: usize,
    pub skipped_symlinks: usize,
    pub skipped_non_regular: usize,
    pub skipped_cross_device: usize,
    pub skipped_empty: usize,
    pub skipped_oversized: usize,
    pub parse_errors: usize,
    pub truncated: bool,
}

/// Reason a candidate file was rejected during secure opening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenRejectReason {
    Symlink,
    NonRegular,
    CrossDevice,
    Empty,
    Oversized,
}

/// Unescape Linux `/proc/mounts` octal escapes (`\040`, `\011`, `\012`, `\134`).
/// Returns `None` if the decoded bytes are invalid UTF-8 or contain NUL/control characters.
fn unescape_proc_mount_field(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let d0 = bytes[i + 1];
            let d1 = bytes[i + 2];
            let d2 = bytes[i + 3];
            if (b'0'..=b'3').contains(&d0)
                && (b'0'..=b'7').contains(&d1)
                && (b'0'..=b'7').contains(&d2)
            {
                let val = ((d0 - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
                if val == 0 {
                    return None;
                }
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    if s.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(s)
}

/// Parse Linux `/proc/mounts` content with strict line and byte caps.
pub fn parse_proc_mounts(content: &str) -> Vec<MountEntry> {
    let mut entries = Vec::new();
    for line in content.lines().take(MAX_MOUNT_LINES) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.len() > 4096 {
            continue;
        }
        let mut parts = trimmed.split_ascii_whitespace();
        let (Some(dev_raw), Some(mp_raw), Some(fs_raw), Some(opts_raw)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };

        let Some(device) = unescape_proc_mount_field(dev_raw) else {
            continue;
        };
        let Some(mount_point_str) = unescape_proc_mount_field(mp_raw) else {
            continue;
        };
        let Some(fs_type) = unescape_proc_mount_field(fs_raw) else {
            continue;
        };

        let read_only = opts_raw.split(',').any(|opt| opt == "ro");
        entries.push(MountEntry {
            device,
            mount_point: PathBuf::from(mount_point_str),
            fs_type,
            read_only,
        });
    }
    entries
}

/// Returns `true` if `device` looks like internal CMU flash, eMMC, NOR/NAND, UBI, loop, or
/// virtual block storage that must NEVER be touched by USB media indexing.
pub fn is_forbidden_internal_device(device: &str) -> bool {
    let lower = device.to_ascii_lowercase();
    let dev_name = lower
        .strip_prefix("/dev")
        .and_then(|s| s.strip_prefix('/'))
        .unwrap_or(&lower);
    const FORBIDDEN_DEV_PREFIXES: &[&str] = &[
        "loop", "dm-", "mapper/", "ram", "zram", "root", "disk", "nvme", "nand", "ubi", "mmcblk",
        "mtd",
    ];
    if FORBIDDEN_DEV_PREFIXES
        .iter()
        .any(|p| dev_name.starts_with(p))
    {
        return true;
    }
    lower.contains("mtd")
        || lower.contains("mmcblk")
        || lower.contains("ubi")
        || lower.contains("nand")
}

/// Strict allowlist check verifying a device path is specifically `/dev/sd[a-z][0-9]*`
/// (e.g. `/dev/sda`, `/dev/sda1`, `/dev/sdb15`) with no traversal or extra segments.
fn is_usb_sd_block_device(device: &str) -> bool {
    let Some(suffix) = device.strip_prefix("/dev/sd") else {
        return false;
    };
    let bytes = suffix.as_bytes();
    if bytes.is_empty() || bytes.len() > 3 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    if bytes.len() > 1 {
        // Optional partition number: ASCII digits, non-zero leading digit
        if bytes[1] == b'0' || !bytes[1..].iter().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    true
}

pub(super) fn path_has_parent_traversal(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

fn is_path_under_allowed_prefix(path: &Path, prefixes: &[PathBuf]) -> bool {
    if !path.is_absolute() || path_has_parent_traversal(path) {
        return false;
    }
    prefixes
        .iter()
        .filter(|p| p.is_absolute() && !path_has_parent_traversal(p))
        .any(|prefix| path.starts_with(prefix))
}

/// Zero-brick mount policy gate: returns `true` ONLY for removable `/dev/sd*` USB drives
/// formatted with a supported removable filesystem and mounted under an allowlisted prefix.
pub fn is_safe_removable_usb_mount(entry: &MountEntry, cfg: &ScannerConfig) -> bool {
    if is_forbidden_internal_device(&entry.device) {
        return false;
    }
    if !is_usb_sd_block_device(&entry.device) {
        return false;
    }
    if !ALLOWED_USB_FS_TYPES
        .iter()
        .any(|fs| entry.fs_type.eq_ignore_ascii_case(fs))
    {
        return false;
    }
    if entry.mount_point == Path::new("/") {
        return false;
    }
    is_path_under_allowed_prefix(&entry.mount_point, &cfg.allowed_mount_prefixes)
}

/// Stateful watcher tracking safe removable USB mount/unmount events across `/proc/mounts` polls.
#[derive(Debug, Clone)]
pub struct UsbMountWatcher {
    cfg: ScannerConfig,
    known: BTreeMap<PathBuf, MountEntry>,
}

impl UsbMountWatcher {
    pub fn new(cfg: ScannerConfig) -> Self {
        Self {
            cfg,
            known: BTreeMap::new(),
        }
    }

    pub fn active_mounts(&self) -> Vec<MountEntry> {
        self.known.values().cloned().collect()
    }

    /// Reconcile a `/proc/mounts` snapshot, returning newly mounted and unmounted USB drives.
    ///
    /// Collapses ALL parsed entries into `BTreeMap<mount_point, MountEntry>` FIRST so the
    /// topmost (last) Linux VFS mount wins at every mount point, and THEN filters by
    /// [`is_safe_removable_usb_mount`] — ensuring an internal flash/tmpfs over-mount strictly
    /// evicts any shadowed removable USB entry.
    pub fn reconcile_proc_mounts(&mut self, proc_mounts_content: &str) -> MountDelta {
        let mut next: BTreeMap<PathBuf, MountEntry> = BTreeMap::new();
        for entry in parse_proc_mounts(proc_mounts_content) {
            next.insert(entry.mount_point.clone(), entry);
        }
        next.retain(|_, entry| is_safe_removable_usb_mount(entry, &self.cfg));

        let mut mounted = Vec::new();
        let mut unmounted = Vec::new();

        for (mp, old_entry) in &self.known {
            match next.get(mp) {
                None => unmounted.push(old_entry.clone()),
                Some(new_entry) if new_entry != old_entry => {
                    // Mount point was replaced by a different device/fs: emit unmount + mount.
                    unmounted.push(old_entry.clone());
                    mounted.push(new_entry.clone());
                }
                Some(_) => {}
            }
        }

        for (mp, new_entry) in &next {
            if !self.known.contains_key(mp) {
                mounted.push(new_entry.clone());
            }
        }

        self.known = next;
        let active = self.known.values().cloned().collect();
        MountDelta {
            mounted,
            unmounted,
            active,
        }
    }

    /// Reconcile `/proc/mounts` fail-closed: rejects oversized or line-truncated snapshots so
    /// trailing over-mounts can never be silently dropped.
    pub fn reconcile_proc_mounts_strict(
        &mut self,
        proc_mounts_content: &str,
    ) -> io::Result<MountDelta> {
        if proc_mounts_content.len() > MAX_PROC_MOUNTS_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "/proc/mounts exceeded MAX_PROC_MOUNTS_BYTES",
            ));
        }
        if proc_mounts_content.lines().count() > MAX_MOUNT_LINES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "/proc/mounts exceeded MAX_MOUNT_LINES",
            ));
        }
        Ok(self.reconcile_proc_mounts(proc_mounts_content))
    }

    /// Read `/proc/mounts` on Linux fail-closed (`<= MAX_PROC_MOUNTS_BYTES` and `<= MAX_MOUNT_LINES`).
    pub fn poll_system_mounts(&mut self) -> io::Result<MountDelta> {
        let file = File::open("/proc/mounts")?;
        let mut buf = Vec::new();
        file.take((MAX_PROC_MOUNTS_BYTES as u64).saturating_add(1))
            .read_to_end(&mut buf)?;
        if buf.len() > MAX_PROC_MOUNTS_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "/proc/mounts exceeded MAX_PROC_MOUNTS_BYTES",
            ));
        }
        let text = String::from_utf8_lossy(&buf);
        self.reconcile_proc_mounts_strict(&text)
    }
}
