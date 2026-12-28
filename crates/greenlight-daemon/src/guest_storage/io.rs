// SPDX-License-Identifier: GPL-3.0-or-later
//! Atomic symlink-safe JSON file I/O for `$MZD_GUEST_DIR/settings.json`.

use super::schema::GuestSettings;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub(super) const SETTINGS_FILE_NAME: &str = "settings.json";
pub(super) const MAX_SETTINGS_BYTES: usize = 64 * 1024;

pub(super) fn write_settings_atomic(
    dir: &Path,
    quota_bytes: usize,
    settings: &GuestSettings,
) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(settings)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let cap = quota_bytes.min(MAX_SETTINGS_BYTES);
    if json.len() > cap {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("guest settings exceed quota ({} > {cap} B)", json.len()),
        ));
    }

    fs::create_dir_all(dir)?;
    if fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guest storage directory must not be a symlink",
        ));
    }

    let target = dir.join(SETTINGS_FILE_NAME);
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guest settings target must not be a symlink",
        ));
    }

    let tmp = dir.join(format!(".{SETTINGS_FILE_NAME}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        #[cfg(target_os = "linux")]
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }

    let res = (|| -> io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(dir_f) = File::open(dir) {
        let _ = dir_f.sync_all();
    }
    Ok(())
}

pub(super) fn load_settings_file(path: &Path) -> Option<GuestSettings> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() as usize > MAX_SETTINGS_BYTES
    {
        return None;
    }
    let raw = fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}
