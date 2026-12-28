//! Symlink-safe, TOCTOU-hardened `O_NOFOLLOW`/`openat` audio file and directory openers.

use super::mounts::{OpenRejectReason, ScannerConfig};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path};

#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

/// Securely open a single audio file without following symlinks or blocking on FIFOs.
///
/// On Unix, opens with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, then `fstat`s the open descriptor
/// to guarantee it is a regular file (`S_IFREG`), resides on `expected_dev` (if provided), and
/// does not exceed `max_file_bytes`.
pub fn open_file_nofollow_regular(
    path: &Path,
    expected_dev: Option<u64>,
    max_file_bytes: u64,
) -> Result<Result<(File, u64), OpenRejectReason>, io::Error> {
    let mut opts = OpenOptions::new();
    opts.read(true);

    #[cfg(unix)]
    {
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }

    let file = match opts.open(path) {
        Ok(f) => f,
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Ok(Err(OpenRejectReason::Symlink));
        }
        Err(e) => return Err(e),
    };

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(Err(OpenRejectReason::NonRegular));
    }

    #[cfg(unix)]
    if let Some(dev) = expected_dev
        && meta.dev() != dev
    {
        return Ok(Err(OpenRejectReason::CrossDevice));
    }
    #[cfg(not(unix))]
    let _ = expected_dev;

    let file_len = meta.len();
    if file_len == 0 {
        return Ok(Err(OpenRejectReason::Empty));
    }
    if file_len > max_file_bytes {
        return Ok(Err(OpenRejectReason::Oversized));
    }

    Ok(Ok((file, file_len)))
}

#[cfg(unix)]
fn verify_dir_nofollow_get_dev(path: &Path) -> Result<Result<u64, OpenRejectReason>, io::Error> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC);
    let dir_fd = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Ok(Err(OpenRejectReason::Symlink));
        }
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => {
            // Linux returns ENOTDIR (instead of ELOOP) when O_NOFOLLOW | O_DIRECTORY hits a symlink.
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Ok(Err(OpenRejectReason::Symlink));
            }
            return Ok(Err(OpenRejectReason::NonRegular));
        }
        Err(e) => return Err(e),
    };
    let meta = dir_fd.metadata()?;
    if !meta.is_dir() {
        return Ok(Err(OpenRejectReason::NonRegular));
    }
    Ok(Ok(meta.dev()))
}

#[cfg(unix)]
pub(super) fn verify_dir_nofollow(
    path: &Path,
    expected_dev: u64,
) -> Result<Result<(), OpenRejectReason>, io::Error> {
    match verify_dir_nofollow_get_dev(path)? {
        Ok(dev) if dev == expected_dev => Ok(Ok(())),
        Ok(_) => Ok(Err(OpenRejectReason::CrossDevice)),
        Err(reason) => Ok(Err(reason)),
    }
}

fn path_has_dot_or_parent_traversal(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

fn anchor_audio_path<'a>(
    path: &'a Path,
    cfg: &'a ScannerConfig,
) -> io::Result<(&'a Path, Vec<&'a OsStr>)> {
    let matched_prefix = cfg
        .allowed_mount_prefixes
        .iter()
        .filter(|p| p.is_absolute() && !path_has_dot_or_parent_traversal(p))
        .find(|prefix| path.starts_with(prefix))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "audio path is outside allowed removable USB mount prefixes",
            )
        })?;

    let rel = path.strip_prefix(matched_prefix).map_err(|_| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "audio path could not be anchored under allowed mount prefix",
        )
    })?;
    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => segments.push(s),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "audio path contains non-normal path segment",
                ));
            }
        }
    }
    Ok((matched_prefix.as_path(), segments))
}

/// Securely open an audio file enforcing [`ScannerConfig`] prefix allowlists, step-by-step
/// `openat(O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC)` traversal anchored at the allowed prefix FD
/// (zero check-then-open symlink TOCTOU), distinct mount-device isolation, and same-`st_dev`
/// verification.
pub fn open_audio_file_within_config(
    path: &Path,
    cfg: &ScannerConfig,
) -> Result<Result<(File, u64), OpenRejectReason>, io::Error> {
    if !path.is_absolute() || path_has_dot_or_parent_traversal(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "audio path must be absolute and contain no '.' or '..' components",
        ));
    }
    if !cfg.enforce_allowed_prefixes {
        return open_file_nofollow_regular(path, None, cfg.effective_max_file_bytes());
    }

    let (matched_prefix, segments) = anchor_audio_path(path, cfg)?;
    if segments.is_empty() {
        return Ok(Err(OpenRejectReason::NonRegular));
    }

    #[cfg(unix)]
    {
        open_audio_under_prefix_unix(matched_prefix, &segments, cfg)
    }

    #[cfg(not(unix))]
    {
        open_audio_under_prefix_non_unix(path, matched_prefix, &segments, cfg)
    }
}

#[cfg(unix)]
fn open_prefix_root_unix(matched_prefix: &Path) -> io::Result<(File, u64)> {
    let c_root = CString::new(matched_prefix.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "mount prefix contains NUL"))?;
    // SAFETY: `c_root` is a valid NUL-terminated path passed to POSIX `open`.
    let root_raw = unsafe {
        libc::open(
            c_root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_raw < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP)
            || (err.raw_os_error() == Some(libc::ENOTDIR)
                && fs::symlink_metadata(matched_prefix).is_ok_and(|m| m.file_type().is_symlink()))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "allowed mount prefix must not be a symlink",
            ));
        }
        return Err(err);
    }
    // SAFETY: `root_raw >= 0` is a newly opened owned FD from `libc::open`.
    let dir_file = File::from(unsafe { OwnedFd::from_raw_fd(root_raw) });
    let prefix_meta = dir_file.metadata()?;
    if !prefix_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "allowed mount prefix must be a real directory",
        ));
    }
    Ok((dir_file, prefix_meta.dev()))
}

#[cfg(unix)]
fn validate_leaf_file_unix(
    file: File,
    meta: &fs::Metadata,
    expected_dev: Option<u64>,
    cfg: &ScannerConfig,
) -> Result<Result<(File, u64), OpenRejectReason>, io::Error> {
    if !meta.is_file() {
        return Ok(Err(OpenRejectReason::NonRegular));
    }
    if cfg.require_distinct_mount_dev && expected_dev.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "audio path resides on rootfs rather than a distinct mounted USB filesystem",
        ));
    }
    if let Some(dev) = expected_dev
        && meta.dev() != dev
    {
        return Ok(Err(OpenRejectReason::CrossDevice));
    }
    let file_len = meta.len();
    if file_len == 0 {
        return Ok(Err(OpenRejectReason::Empty));
    }
    if file_len > cfg.effective_max_file_bytes() {
        return Ok(Err(OpenRejectReason::Oversized));
    }
    Ok(Ok((file, file_len)))
}

#[cfg(unix)]
fn open_audio_under_prefix_unix(
    matched_prefix: &Path,
    segments: &[&OsStr],
    cfg: &ScannerConfig,
) -> Result<Result<(File, u64), OpenRejectReason>, io::Error> {
    let (mut dir_file, prefix_dev) = open_prefix_root_unix(matched_prefix)?;
    let prefix_is_distinct_mount = matched_prefix
        .parent()
        .and_then(|p| fs::symlink_metadata(p).ok())
        .is_some_and(|pm| pm.dev() != prefix_dev);
    let mut expected_dev: Option<u64> =
        if !cfg.require_distinct_mount_dev || prefix_is_distinct_mount {
            Some(prefix_dev)
        } else {
            None
        };

    let mut cur_path = matched_prefix.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        cur_path.push(seg);
        let is_last = idx + 1 == segments.len();
        let c_seg = CString::new(seg.as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio path segment contains NUL",
            )
        })?;
        let flags = if is_last {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        };
        // SAFETY: `dir_file` is an open directory FD and `c_seg` is a NUL-terminated path entry.
        let next_raw = unsafe { libc::openat(dir_file.as_raw_fd(), c_seg.as_ptr(), flags) };
        if next_raw < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Ok(Err(OpenRejectReason::Symlink));
            }
            if !is_last && err.raw_os_error() == Some(libc::ENOTDIR) {
                if fs::symlink_metadata(&cur_path).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Ok(Err(OpenRejectReason::Symlink));
                }
                return Ok(Err(OpenRejectReason::NonRegular));
            }
            return Err(err);
        }

        // SAFETY: `next_raw >= 0` is a newly opened owned FD from `libc::openat`.
        let next_file = File::from(unsafe { OwnedFd::from_raw_fd(next_raw) });
        let meta = next_file.metadata()?;
        if is_last {
            return validate_leaf_file_unix(next_file, &meta, expected_dev, cfg);
        }
        if !meta.is_dir() {
            return Ok(Err(OpenRejectReason::NonRegular));
        }
        let step_dev = meta.dev();
        if let Some(dev) = expected_dev {
            if step_dev != dev {
                return Ok(Err(OpenRejectReason::CrossDevice));
            }
        } else if step_dev != prefix_dev {
            expected_dev = Some(step_dev);
        }
        dir_file = next_file;
    }

    Ok(Err(OpenRejectReason::NonRegular))
}

#[cfg(not(unix))]
fn open_audio_under_prefix_non_unix(
    path: &Path,
    matched_prefix: &Path,
    segments: &[&OsStr],
    cfg: &ScannerConfig,
) -> Result<Result<(File, u64), OpenRejectReason>, io::Error> {
    let mut cur = matched_prefix.to_path_buf();
    for seg in &segments[..segments.len() - 1] {
        cur.push(seg);
        let sm = fs::symlink_metadata(&cur)?;
        if sm.file_type().is_symlink() {
            return Ok(Err(OpenRejectReason::Symlink));
        }
        if !sm.is_dir() {
            return Ok(Err(OpenRejectReason::NonRegular));
        }
    }
    open_file_nofollow_regular(path, None, cfg.effective_max_file_bytes())
}
