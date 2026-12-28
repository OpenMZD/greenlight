// SPDX-License-Identifier: GPL-3.0-or-later
//! Mazda CarPlay OEM Return icon loading, atomic embedded fallback materialization, and
//! owned [`OemIconStore`] synchronization with `cprxd`.

use greenlight_carplay::{ContinuityCommand, OemIconSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const CANONICAL_OEM_ICON_DIR: &str = "/usr/share/mzd/guest/greenlight/assets/carplay-oem";
pub const LEGACY_OEM_ICON_DIR: &str = "/usr/share/greenlight/assets";
pub(super) const EMBEDDED_OEM_ICONS: [(&str, &[u8]); 3] = [
    (
        "carplay-mazda-oem-120.png",
        include_bytes!("../../../../assets/carplay-oem/carplay-mazda-oem-120.png"),
    ),
    (
        "carplay-mazda-oem-180.png",
        include_bytes!("../../../../assets/carplay-oem/carplay-mazda-oem-180.png"),
    ),
    (
        "carplay-mazda-oem-256.png",
        include_bytes!("../../../../assets/carplay-oem/carplay-mazda-oem-256.png"),
    ),
];

fn ensure_dir_0755_no_symlink(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink oem icon dir: {}", dir.display()));
            }
            if !meta.is_dir() {
                return Err(format!("oem icon path is not a dir: {}", dir.display()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)
                .map_err(|err| format!("create_dir_all({}): {err}", dir.display()))?;
        }
        Err(e) => {
            return Err(format!("symlink_metadata({}): {e}", dir.display()));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod 0755 {}: {e}", dir.display()))?;
    }
    Ok(())
}

fn write_file_atomic_0644_nofollow(dir: &Path, fname: &str, bytes: &[u8]) -> Result<(), String> {
    let dest = dir.join(fname);
    if let Ok(meta) = fs::symlink_metadata(&dest)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing to overwrite symlink oem icon: {}",
            dest.display()
        ));
    }
    let tmp = dir.join(format!(".{fname}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("open tmp {}: {e}", tmp.display()))?;
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write tmp {}: {e}", tmp.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = file.set_permissions(fs::Permissions::from_mode(0o644)) {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(format!("chmod 0644 {}: {e}", tmp.display()));
        }
    }
    drop(file);

    if let Ok(meta) = fs::symlink_metadata(&dest)
        && meta.file_type().is_symlink()
    {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "refusing to rename over symlink oem icon: {}",
            dest.display()
        ));
    }
    fs::rename(&tmp, &dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), dest.display())
    })
}

pub fn materialize_embedded_oem_icons(dir: &Path) -> Result<OemIconSet, String> {
    ensure_dir_0755_no_symlink(dir)?;
    for (fname, bytes) in EMBEDDED_OEM_ICONS {
        write_file_atomic_0644_nofollow(dir, fname, bytes)?;
    }
    OemIconSet::load_from_dir(dir)
        .map_err(|e| format!("validate embedded oem icons in {}: {e}", dir.display()))
}

pub fn load_oem_icons_with_search(
    env_dir: Option<&Path>,
    disk_dirs: &[&Path],
    fallback_dir: &Path,
) -> Result<(OemIconSet, PathBuf, &'static str), String> {
    if let Some(dir) = env_dir {
        match OemIconSet::load_from_dir(dir) {
            Ok(set) => return Ok((set, dir.to_path_buf(), "env")),
            Err(e) => {
                gl_warn!(
                    "CARPLAY_OEM_ICONS_ERR: explicit GL_OEM_ICON_DIR={} failed: {e}",
                    dir.display()
                );
            }
        }
    }
    for dir in disk_dirs {
        if let Ok(set) = OemIconSet::load_from_dir(dir) {
            return Ok((set, (*dir).to_path_buf(), "disk"));
        }
    }
    match materialize_embedded_oem_icons(fallback_dir) {
        Ok(set) => Ok((set, fallback_dir.to_path_buf(), "embedded")),
        Err(e) => Err(format!(
            "all disk dirs ({}) absent/invalid and embedded fallback {} failed: {e}",
            disk_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            fallback_dir.display()
        )),
    }
}

pub fn try_load_oem_icons_in(run_dir: &Path) -> Option<OemIconSet> {
    let env_dir = std::env::var_os("GL_OEM_ICON_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let fallback_dir = run_dir.join("greenlight-oem-icons");
    let disk_dirs = [
        Path::new(CANONICAL_OEM_ICON_DIR),
        Path::new(LEGACY_OEM_ICON_DIR),
    ];
    match load_oem_icons_with_search(env_dir.as_deref(), &disk_dirs, &fallback_dir) {
        Ok((set, dir, source)) => {
            gl_log!(
                "CARPLAY_OEM_ICONS_READY: source={source} dir={} sizes=120,180,256",
                dir.display()
            );
            Some(set)
        }
        Err(e) => {
            gl_warn!("CARPLAY_OEM_ICONS_ERR: {e}");
            None
        }
    }
}

/// Owned Mazda OEM Return icon store managing deferred background load and Continuity sync.
pub(super) struct OemIconStore {
    icons: Option<OemIconSet>,
    loaded: bool,
}

impl OemIconStore {
    pub(super) fn new(icons: Option<OemIconSet>) -> Self {
        Self {
            loaded: icons.is_some(),
            icons,
        }
    }

    /// Attach asynchronously loaded OEM icons, returning `Some(SetOemIcons)` when Continuity is
    /// already connected (or logging loudly if loading failed).
    pub(super) fn set_icons(
        &mut self,
        icons: Option<OemIconSet>,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        self.loaded = true;
        self.icons = icons;
        if !continuity_connected {
            return None;
        }
        if let Some(ref set) = self.icons {
            Some(set.to_set_oem_icons_command())
        } else {
            gl_warn!("CARPLAY_OEM_ICONS_ERR: deferred OEM icon load completed with oem_icons=None");
            None
        }
    }

    /// Emit `SetOemIcons` on Continuity connect/reconnect (logging loudly if deferred load failed).
    pub(super) fn command_on_continuity_connect(&self) -> Option<ContinuityCommand> {
        if let Some(ref set) = self.icons {
            Some(set.to_set_oem_icons_command())
        } else {
            if self.loaded {
                gl_warn!("CARPLAY_OEM_ICONS_ERR: continuity connected with oem_icons=None");
            }
            None
        }
    }

    /// Emit `SetOemIcons` when already loaded (used on CarPlay connect or `OemIconRequested`).
    pub(super) fn command_if_present(&self) -> Option<ContinuityCommand> {
        self.icons
            .as_ref()
            .map(OemIconSet::to_set_oem_icons_command)
    }
}
