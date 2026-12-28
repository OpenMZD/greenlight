//! Symlink-safe, bounded-size `.glmap` file reader and security policy types.

use crate::format::{MAX_PACK_BYTES, MapError};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
use std::ffi::CString;
#[cfg(not(unix))]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Default allowed offline map pack directories on Greenlight OS (zero internal flash touches).
pub const DEFAULT_ALLOWED_MAP_ROOTS: &[&str] = &[
    "/mnt/data/greenlight-data/maps",
    "/data/maps",
    "/var/lib/greenlight/maps",
    "/mnt/usb/maps",
    "/run/mzd/maps",
];

/// Default maximum decoded tiles retained simultaneously in RAM.
pub const DEFAULT_MAX_CACHED_TILES: usize = 64;
/// Hard ceiling on LRU tile cache entries.
pub const MAX_CACHED_TILES_HARD_CAP: usize = 512;

/// Security & memory policy for [`super::TileStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileStoreConfig {
    pub allowed_pack_roots: Vec<PathBuf>,
    pub enforce_allowed_roots: bool,
    pub max_pack_bytes: usize,
    pub max_cached_tiles: usize,
}

impl Default for TileStoreConfig {
    fn default() -> Self {
        Self::mazda_default()
    }
}

impl TileStoreConfig {
    pub fn mazda_default() -> Self {
        Self {
            allowed_pack_roots: DEFAULT_ALLOWED_MAP_ROOTS
                .iter()
                .map(PathBuf::from)
                .collect(),
            enforce_allowed_roots: true,
            max_pack_bytes: MAX_PACK_BYTES,
            max_cached_tiles: DEFAULT_MAX_CACHED_TILES,
        }
    }

    /// Test helper pinning allowed roots to a temporary directory while keeping all symlink,
    /// FIFO, size, and CRC32 checks active.
    pub fn for_test_root(root: impl Into<PathBuf>) -> Self {
        Self {
            allowed_pack_roots: vec![root.into()],
            enforce_allowed_roots: true,
            max_pack_bytes: MAX_PACK_BYTES,
            max_cached_tiles: DEFAULT_MAX_CACHED_TILES,
        }
    }

    pub(super) fn effective_max_pack_bytes(&self) -> usize {
        self.max_pack_bytes.clamp(64, MAX_PACK_BYTES)
    }

    pub(super) fn effective_max_cached_tiles(&self) -> usize {
        self.max_cached_tiles.clamp(1, MAX_CACHED_TILES_HARD_CAP)
    }
}

/// Anti-rollback policy for OTA map pack updates (`#4` `OtaAssetKind::OsmTiles`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OtaSwapPolicy {
    /// If `true`, only strictly higher `pack_version` values are accepted (`new > current`).
    /// If `false`, re-applying the same `pack_version` (`new >= current`) is allowed.
    pub require_strictly_newer: bool,
}

fn path_has_dot_or_parent_traversal(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || path
            .as_os_str()
            .as_encoded_bytes()
            .split(|&b| b == b'/')
            .any(|seg| seg == b"." || seg == b"..")
}

fn find_allowed_root<'a>(path: &Path, cfg: &'a TileStoreConfig) -> Result<&'a Path, MapError> {
    cfg.allowed_pack_roots
        .iter()
        .filter(|r| r.is_absolute() && !path_has_dot_or_parent_traversal(r))
        .find(|root| path.starts_with(root))
        .map(PathBuf::as_path)
        .ok_or(MapError::PermissionDenied(
            "map pack path is outside allowed map directories",
        ))
}

/// Securely read a `.glmap` file enforcing allowed root prefixes, step-by-step
/// `openat(O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC)` anchored at the root FD (zero check-then-open
/// symlink TOCTOU), `fstat` regular-file + `st_dev` verification, fallible buffer reservation,
/// and bounded read cap.
pub fn read_pack_file_secure(path: &Path, cfg: &TileStoreConfig) -> Result<Vec<u8>, MapError> {
    if !path.is_absolute() || path_has_dot_or_parent_traversal(path) {
        return Err(MapError::PermissionDenied(
            "map pack path must be absolute and contain no '.' or '..' components",
        ));
    }

    let max_bytes = cfg.effective_max_pack_bytes();
    let file = open_pack_file(path, cfg)?;
    read_bounded_regular_file(file, max_bytes)
}

#[cfg(unix)]
fn open_pack_file(path: &Path, cfg: &TileStoreConfig) -> Result<File, MapError> {
    if cfg.enforce_allowed_roots {
        open_pack_under_root_unix(path, cfg)
    } else {
        open_pack_unrestricted_unix(path)
    }
}

#[cfg(unix)]
fn open_root_dir_unix(matched_root: &Path) -> Result<(File, u64), MapError> {
    let c_root = CString::new(matched_root.as_os_str().as_bytes())
        .map_err(|_| MapError::PermissionDenied("allowed map root contains NUL"))?;
    // SAFETY: `c_root` is a valid NUL-terminated path passed to POSIX `open`.
    let root_raw = unsafe {
        libc::open(
            c_root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_raw < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP)
            || (err.raw_os_error() == Some(libc::ENOTDIR)
                && fs::symlink_metadata(matched_root).is_ok_and(|m| m.file_type().is_symlink()))
        {
            return Err(MapError::PermissionDenied(
                "allowed map root must be a real directory (not a symlink)",
            ));
        }
        return Err(MapError::Io(err.to_string()));
    }
    // SAFETY: `root_raw >= 0` is a newly opened owned FD from `libc::open`.
    let dir_file = File::from(unsafe { OwnedFd::from_raw_fd(root_raw) });
    let root_meta = dir_file
        .metadata()
        .map_err(|e| MapError::Io(e.to_string()))?;
    if !root_meta.is_dir() {
        return Err(MapError::PermissionDenied(
            "allowed map root must be a real directory",
        ));
    }
    Ok((dir_file, root_meta.dev()))
}

#[cfg(unix)]
fn open_pack_under_root_unix(path: &Path, cfg: &TileStoreConfig) -> Result<File, MapError> {
    let matched_root = find_allowed_root(path, cfg)?;
    let rel = path.strip_prefix(matched_root).map_err(|_| {
        MapError::PermissionDenied("map pack path could not be anchored under allowed root")
    })?;
    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => segments.push(s),
            _ => {
                return Err(MapError::PermissionDenied(
                    "map pack path contains non-normal segment",
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err(MapError::PermissionDenied(
            "map pack path must name a file inside allowed map directory",
        ));
    }

    let (mut dir_file, root_dev) = open_root_dir_unix(matched_root)?;
    let mut cur_path = matched_root.to_path_buf();
    let mut leaf_file: Option<File> = None;

    for (idx, seg) in segments.iter().enumerate() {
        cur_path.push(seg);
        let is_last = idx + 1 == segments.len();
        let c_seg = CString::new(seg.as_bytes())
            .map_err(|_| MapError::PermissionDenied("map pack segment contains NUL"))?;
        let flags = if is_last {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        };
        // SAFETY: `dir_file` is a valid open directory FD and `c_seg` is a NUL-terminated entry name.
        let next_raw = unsafe { libc::openat(dir_file.as_raw_fd(), c_seg.as_ptr(), flags) };
        if next_raw < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err(MapError::PermissionDenied(
                    "refusing to traverse or open symlink map pack path",
                ));
            }
            if !is_last && err.raw_os_error() == Some(libc::ENOTDIR) {
                if fs::symlink_metadata(&cur_path).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(MapError::PermissionDenied(
                        "map pack path traverses a symlink beneath allowed root",
                    ));
                }
                return Err(MapError::PermissionDenied(
                    "intermediate map pack component is not a directory",
                ));
            }
            return Err(MapError::Io(err.to_string()));
        }

        // SAFETY: `next_raw >= 0` is a newly opened owned FD from `libc::openat`.
        let next_file = File::from(unsafe { OwnedFd::from_raw_fd(next_raw) });
        let meta = next_file
            .metadata()
            .map_err(|e| MapError::Io(e.to_string()))?;
        if meta.dev() != root_dev {
            return Err(MapError::PermissionDenied(
                "map pack crossed filesystem boundary",
            ));
        }
        if is_last {
            if !meta.is_file() {
                return Err(MapError::PermissionDenied(
                    "map pack must be a regular file (rejected FIFO/device/directory)",
                ));
            }
            leaf_file = Some(next_file);
        } else {
            if !meta.is_dir() {
                return Err(MapError::PermissionDenied(
                    "intermediate map pack component is not a directory",
                ));
            }
            dir_file = next_file;
        }
    }

    leaf_file.ok_or(MapError::PermissionDenied("missing map pack filename"))
}

#[cfg(unix)]
fn open_pack_unrestricted_unix(path: &Path) -> Result<File, MapError> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| MapError::PermissionDenied("map pack path contains NUL"))?;
    // SAFETY: `c_path` is a valid NUL-terminated path passed to POSIX `open`.
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(MapError::PermissionDenied(
                "refusing to open symlink map pack",
            ));
        }
        return Err(MapError::Io(err.to_string()));
    }
    // SAFETY: `raw >= 0` is a newly opened owned FD from `libc::open`.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(raw) }))
}

#[cfg(not(unix))]
fn open_pack_file(path: &Path, cfg: &TileStoreConfig) -> Result<File, MapError> {
    if cfg.enforce_allowed_roots {
        let matched_root = find_allowed_root(path, cfg)?;
        if let Ok(rel) = path.strip_prefix(matched_root) {
            let mut cur = matched_root.to_path_buf();
            let comps: Vec<_> = rel.components().collect();
            for comp in comps.iter().take(comps.len().saturating_sub(1)) {
                cur.push(comp);
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|e| MapError::Io(format!("stat intermediate dir: {e}")))?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(MapError::PermissionDenied(
                        "map pack path traverses a symlink beneath allowed root",
                    ));
                }
            }
        }
    }
    OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| MapError::Io(e.to_string()))
}

fn read_bounded_regular_file(file: File, max_bytes: usize) -> Result<Vec<u8>, MapError> {
    let meta = file.metadata().map_err(|e| MapError::Io(e.to_string()))?;
    if !meta.is_file() {
        return Err(MapError::PermissionDenied(
            "map pack must be a regular file (rejected FIFO/device/directory)",
        ));
    }
    let file_len = meta.len();
    if file_len == 0 {
        return Err(MapError::Truncated);
    }
    if file_len > max_bytes as u64 {
        return Err(MapError::PackTooLarge {
            size: usize::try_from(file_len).unwrap_or(usize::MAX),
            max: max_bytes,
        });
    }

    // Fallible reservation protects the 1 GiB CMU against OOM abort under memory pressure.
    let mut buf = Vec::new();
    buf.try_reserve_exact((file_len as usize).min(max_bytes))
        .map_err(|_| MapError::LimitExceeded("insufficient memory to reserve map pack buffer"))?;
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| MapError::Io(e.to_string()))?;
    if buf.len() > max_bytes {
        return Err(MapError::PackTooLarge {
            size: buf.len(),
            max: max_bytes,
        });
    }

    Ok(buf)
}
