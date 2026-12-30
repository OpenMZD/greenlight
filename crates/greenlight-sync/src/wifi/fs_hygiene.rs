//! Secure POSIX file hygiene helpers for `wpa_supplicant.conf` and scoped daemon pidfiles.

use super::WifiError;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Create (if needed) and verify a `0700` non-symlink directory atomically via `O_NOFOLLOW | O_DIRECTORY`.
pub fn ensure_secure_dir(dir: &Path) -> Result<(), WifiError> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(WifiError::WpaConfigFailed(format!(
                "{} is not a real directory (symlink or non-dir rejected)",
                dir.display()
            )));
        }
    } else {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| WifiError::WpaConfigFailed(format!("mkdir {}: {e}", dir.display())))?;
    }

    let dir_fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| {
            WifiError::WpaConfigFailed(format!("open secure dir {}: {e}", dir.display()))
        })?;
    dir_fd
        .set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(|e| WifiError::WpaConfigFailed(format!("chmod 0700 {}: {e}", dir.display())))?;
    Ok(())
}

/// Write `wpa_supplicant.conf` safely:
/// 1. Ensure parent dir is a `0700` non-symlink directory.
/// 2. Unlink any stale file or symlink at `path` (never following symlinks).
/// 3. Create brand-new inode with `O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC` and mode `0600`.
/// 4. Enforce `0600` via `fchmod`, write bytes, `flush`, and `sync_all`.
pub fn write_wpa_config_secure(path: &Path, content: &str) -> Result<(), WifiError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_secure_dir(parent)?;
    }

    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(WifiError::WpaConfigFailed(format!(
                "unlink stale {}: {e}",
                path.display()
            )));
        }
    }

    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| WifiError::WpaConfigFailed(format!("create {}: {e}", path.display())))?;
    f.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| WifiError::WpaConfigFailed(format!("fchmod 0600 {}: {e}", path.display())))?;
    f.write_all(content.as_bytes())
        .map_err(|e| WifiError::WpaConfigFailed(format!("write {}: {e}", path.display())))?;
    f.flush()
        .map_err(|e| WifiError::WpaConfigFailed(format!("flush {}: {e}", path.display())))?;
    sync_file_strict(&f)
        .map_err(|e| WifiError::WpaConfigFailed(format!("fsync {}: {e}", path.display())))?;
    Ok(())
}

/// Sync a file cleanly across Linux ext4/tmpfs and macOS APFS without silently ignoring real I/O
/// errors (falls back from macOS `F_FULLFSYNC` to `libc::fsync` only on `EINVAL`/`ENOTSUP`,
/// retrying on `EINTR`).
fn sync_file_strict(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if is_fullfsync_unsupported(&e) => loop {
            // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
            let rc = unsafe { libc::fsync(file.as_raw_fd()) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        },
        Err(e) => Err(e),
    }
}

#[allow(unreachable_patterns)]
fn is_fullfsync_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::ENOTSUP) | Some(libc::EOPNOTSUPP)
    )
}

/// Overwrite `wpa_supplicant.conf` contents with zeros and `fsync` BEFORE unlinking.
/// Never follows symlinks (`O_NOFOLLOW`).
pub fn remove_wpa_config_secure(path: &Path) -> Result<(), WifiError> {
    let mut teardown_err: Option<WifiError> = None;
    match OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(mut f) => {
            if let Ok(meta) = f.metadata()
                && meta.file_type().is_file()
            {
                let mut remaining = meta.len();
                let zeros = [0u8; 4096];
                while remaining > 0 {
                    let chunk = remaining.min(zeros.len() as u64) as usize;
                    if let Err(e) = f.write_all(&zeros[..chunk]) {
                        teardown_err = Some(WifiError::TeardownFailed(format!(
                            "zeroize {}: {e}",
                            path.display()
                        )));
                        break;
                    }
                    remaining -= chunk as u64;
                }
                if teardown_err.is_none() {
                    if let Err(e) = f.flush() {
                        teardown_err = Some(WifiError::TeardownFailed(format!(
                            "flush zeroized {}: {e}",
                            path.display()
                        )));
                    } else if let Err(e) = sync_file_strict(&f) {
                        teardown_err = Some(WifiError::TeardownFailed(format!(
                            "fsync zeroized {}: {e}",
                            path.display()
                        )));
                    }
                }
            }
            drop(f);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            // Symlink at path: do not follow, just unlink below.
        }
        Err(e) => {
            return Err(WifiError::TeardownFailed(format!(
                "open for zeroize {}: {e}",
                path.display()
            )));
        }
    }

    // Always attempt unlink even if zeroize/flush/fsync failed so secret credentials are never stranded.
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(WifiError::TeardownFailed(format!(
                "unlink {}: {e}",
                path.display()
            )));
        }
    }

    if let Some(err) = teardown_err {
        return Err(err);
    }
    Ok(())
}

/// Stop a single daemon tracked by `pid_path` using `SIGTERM` -> poll -> `SIGKILL` escalation,
/// then unlink the pidfile. Never kills PID `<= 1` and verifies `/proc/<pid>/comm` on Linux
/// to guard against PID reuse.
pub fn stop_pidfile(
    pid_path: &Path,
    expected_comm: Option<&str>,
    grace: Duration,
) -> Result<(), WifiError> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(pid_path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            let _ = fs::remove_file(pid_path);
            return Ok(());
        }
        Err(e) => {
            return Err(WifiError::TeardownFailed(format!(
                "open pidfile {}: {e}",
                pid_path.display()
            )));
        }
    };

    let mut buf = Vec::new();
    let _ = f.take(64).read_to_end(&mut buf);
    let pid_str = String::from_utf8_lossy(&buf);
    let Ok(pid) = pid_str.trim().parse::<libc::pid_t>() else {
        let _ = fs::remove_file(pid_path);
        return Ok(());
    };
    if pid <= 1 {
        let _ = fs::remove_file(pid_path);
        return Ok(());
    }

    // On Linux, verify `/proc/<pid>/comm` matches the expected process name before signaling.
    #[cfg(target_os = "linux")]
    if let Some(expected) = expected_comm {
        let comm_path = format!("/proc/{pid}/comm");
        if let Ok(comm) = fs::read_to_string(&comm_path)
            && !comm.trim().starts_with(expected)
        {
            let _ = fs::remove_file(pid_path);
            return Ok(());
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = expected_comm;

    // SAFETY: `pid > 1` is validated above; sending SIGTERM to our scoped child PID is safe.
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    if rc == 0 {
        let deadline = std::time::Instant::now() + grace;
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            // SAFETY: signal 0 checks process existence without delivering a signal.
            let probe = unsafe { libc::kill(pid, 0) };
            if probe != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !exited {
            // SAFETY: escalate to SIGKILL if the scoped daemon ignored SIGTERM past grace window.
            let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
            let kill_deadline = std::time::Instant::now() + Duration::from_millis(250);
            while std::time::Instant::now() < kill_deadline {
                // SAFETY: signal 0 checks process existence without delivering a signal.
                let probe = unsafe { libc::kill(pid, 0) };
                if probe != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    let _ = fs::remove_file(pid_path);
    Ok(())
}

/// Write a sysctl control value without following symlinks or creating missing files.
///
/// Missing sysctl paths (for example, kernels without IPv6 sysctl nodes) return `Ok(())`.
/// Symlinks, directories, and non-regular files fail closed via both `symlink_metadata` and
/// atomic `O_NOFOLLOW | O_CLOEXEC` open verification.
pub(super) fn write_sysctl_value_no_follow(path: &Path, value: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "path is not a regular file (symlink or special file rejected)",
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }

    let mut f = match OpenOptions::new()
        .write(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let meta = f.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "opened descriptor is not a regular file",
        ));
    }
    f.write_all(value.as_bytes())?;
    Ok(())
}

/// Assert IPv4-only operation (`disable_ipv6 = 1`) at a sysctl `path` without following symlinks.
///
/// Returns `Ok(())` cleanly if `path` does not exist; rejects symlinks and non-regular files
/// without modifying their target.
pub fn enforce_iface_ipv4_only_at(path: &Path) -> io::Result<()> {
    write_sysctl_value_no_follow(path, "1\n")
}

/// Resolve and validate an executable system helper path (such as `/usr/sbin/mzd-wifi-ap`, which
/// Mazda Gen-1 base images install as a symlink to `../../etc/mzd/init/mzd-wifi-ap.sh`).
///
/// Fails closed (`None`) unless the canonical target is:
/// - a regular non-symlink executable file (`mode & 0o111 != 0`),
/// - NOT group- or world-writable (`mode & 0o022 == 0`),
/// - owned by `root` (or the current effective UID when running non-root tests), and
/// - inside a non-world-writable parent directory (`parent_mode & 0o002 == 0`).
pub fn resolve_trusted_helper_path(path: &Path) -> Option<PathBuf> {
    let link_meta = fs::symlink_metadata(path).ok()?;
    let target = if link_meta.file_type().is_symlink() {
        fs::canonicalize(path).ok()?
    } else if link_meta.file_type().is_file() {
        path.to_path_buf()
    } else {
        return None;
    };

    let target_meta = fs::symlink_metadata(&target).ok()?;
    if target_meta.file_type().is_symlink() || !target_meta.file_type().is_file() {
        return None;
    }
    let mode = target_meta.permissions().mode();
    if (mode & 0o111) == 0 || (mode & 0o022) != 0 {
        return None;
    }
    // SAFETY: `libc::geteuid` has no preconditions or side effects.
    let euid = unsafe { libc::geteuid() };
    let uid = target_meta.uid();
    if uid != 0 && uid != euid {
        return None;
    }
    let parent = target.parent()?;
    let parent_meta = fs::metadata(parent).ok()?;
    if !parent_meta.file_type().is_dir() || (parent_meta.permissions().mode() & 0o002) != 0 {
        return None;
    }
    Some(target)
}
