// SPDX-License-Identifier: GPL-3.0-or-later
//! Isolated Crash-Safe Guest Storage under `$MZD_GUEST_DIR` (`PROTOCOL_V1.md` §9).
//!
//! Replaces the 4.4k-LOC embedded `persistence.rs` block/mount/vault manager with a clean,
//! atomic single-file JSON preference store inside `$MZD_GUEST_DIR` (default
//! `/var/lib/mzd/guest/greenlight`). Layer 1 (`mzd-persist`) handles removable `GL_DATA` and
//! double-buffered CRC32 `mmcblk0boot1` synchronization inside Mazda's 410 ms ACC-OFF window.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod async_flusher;
mod io;
mod schema;

pub use async_flusher::AsyncGuestStorageFlusher;
pub use schema::{
    CURRENT_SETTINGS_SCHEMA, CachedPairedDevice, DEFAULT_TIMEZONE, FmPreset, GuestSettings,
    MAX_CACHED_PAIRED_DEVICES, MAX_RADIO_PRESETS, MAX_RECENT_DRIVES, PersistedMaintenanceSchedules,
    PersistedMaintenanceSlot, PersistedRecentDrive,
};

use greenlight_kodo::state::KodoMaintenanceSchedules;
use io::{MAX_SETTINGS_BYTES, SETTINGS_FILE_NAME, load_settings_file, write_settings_atomic};
use mzd_protocol::ENV_GUEST_DIR;
use schema::{sanitize_cached_paired_devices, sanitize_recent_drives};
use std::path::{Path, PathBuf};

pub const DEFAULT_GUEST_DIR: &str = "/var/lib/mzd/guest/greenlight";

/// Atomic crash-safe settings store rooted strictly inside `$MZD_GUEST_DIR`.
pub struct GuestStorage {
    dir: PathBuf,
    quota_bytes: usize,
    settings: GuestSettings,
    dirty: bool,
}

impl GuestStorage {
    /// Resolve `$MZD_GUEST_DIR` (falling back to [`DEFAULT_GUEST_DIR`]) and load settings cleanly.
    pub fn open_from_env() -> Self {
        let dir = std::env::var_os(ENV_GUEST_DIR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_GUEST_DIR));
        Self::open(dir, 16 * 1024 * 1024)
    }

    pub fn open(dir: PathBuf, quota_bytes: usize) -> Self {
        let mut settings = load_settings_file(&dir.join(SETTINGS_FILE_NAME)).unwrap_or_default();
        settings.sanitize();
        Self {
            dir,
            quota_bytes: quota_bytes.max(MAX_SETTINGS_BYTES),
            settings,
            dirty: false,
        }
    }

    /// Update root dir & quota from `EvtHello.guest_storage` when `$MZD_GUEST_DIR` wasn't set.
    /// Returns `true` when settings were reloaded from a newly adopted directory.
    pub fn adopt_hello_storage(&mut self, path: &str, quota_bytes: u64) -> bool {
        if quota_bytes > 0 {
            self.quota_bytes = (quota_bytes as usize).min(64 * 1024 * 1024);
        }
        if std::env::var_os(ENV_GUEST_DIR).is_none() && !path.is_empty() {
            let new_dir = PathBuf::from(path);
            if new_dir != self.dir {
                self.dir = new_dir;
                if let Some(mut loaded) = load_settings_file(&self.dir.join(SETTINGS_FILE_NAME)) {
                    loaded.sanitize();
                    self.settings = loaded;
                    self.dirty = false;
                    return true;
                }
            }
        }
        false
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn settings(&self) -> &GuestSettings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut GuestSettings {
        self.dirty = true;
        &mut self.settings
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Update `cached_paired_devices` ONLY when the sanitized list actually changed, preventing
    /// unnecessary steady-state eMMC writes when BlueZ/CarPlay re-emit identical snapshots.
    pub fn sync_cached_paired_devices(&mut self, next: &[CachedPairedDevice]) -> bool {
        let sanitized = sanitize_cached_paired_devices(next);
        if self.settings.cached_paired_devices == sanitized {
            return false;
        }
        self.settings.cached_paired_devices = sanitized;
        self.dirty = true;
        true
    }

    /// Record a completed drive's average fuel consumption (`dist_km >= 1.0`, valid `l_per_100km`)
    /// into the bounded 6-entry `recent_drives` history ring.
    pub fn record_recent_drive(&mut self, l_per_100km: f32, dist_km: f32, utc_day: u32) -> bool {
        if !l_per_100km.is_finite()
            || !(0.5..=60.0).contains(&l_per_100km)
            || !dist_km.is_finite()
            || dist_km < 1.0
            || dist_km > 50_000.0
        {
            return false;
        }
        let mut next = self.settings.recent_drives.clone();
        next.push(PersistedRecentDrive {
            l_per_100km,
            dist_km,
            utc_day,
        });
        self.settings.recent_drives = sanitize_recent_drives(&next);
        self.dirty = true;
        true
    }

    /// Persist updated Concept C Maintenance schedules ONLY when values actually changed.
    pub fn set_maintenance_schedules(&mut self, sched: KodoMaintenanceSchedules) -> bool {
        let next = PersistedMaintenanceSchedules::from_kodo(sched);
        if self.settings.maintenance_schedules == next {
            return false;
        }
        self.settings.maintenance_schedules = next;
        self.dirty = true;
        true
    }

    /// Promote (or insert) the most recently connected wireless CarPlay phone to index 0 so the
    /// next boot immediately displays that phone on Home Stop 0 from Frame 0.
    ///
    /// Matches canonical Bluetooth MAC ASCII case-insensitively first (disambiguating duplicate
    /// display names such as two `"iPhone"` devices), falling back to curly-apostrophe-folded name
    /// matching only when no MAC is supplied or the existing cached slot has an empty MAC.
    pub fn promote_cached_paired_device(
        &mut self,
        address: Option<&str>,
        raw_name: Option<&str>,
    ) -> bool {
        let addr = address
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_uppercase);
        let name = raw_name
            .map(|s| s.trim().chars().take(48).collect::<String>())
            .filter(|s| !s.is_empty());
        if addr.is_none() && name.is_none() {
            return false;
        }
        let mut next = self.settings.cached_paired_devices.clone();
        let matched_pos = if let Some(ref a) = addr {
            next.iter()
                .position(|d| !d.address.is_empty() && d.address.eq_ignore_ascii_case(a))
                .or_else(|| {
                    name.as_deref().and_then(|n| {
                        next.iter()
                            .position(|d| d.address.is_empty() && cached_names_match(&d.name, n))
                    })
                })
        } else {
            name.as_deref()
                .and_then(|n| next.iter().position(|d| cached_names_match(&d.name, n)))
        };
        if let Some(pos) = matched_pos {
            let mut item = next.remove(pos);
            if item.address.is_empty()
                && let Some(a) = addr
            {
                item.address = a;
            }
            if let Some(n) = name
                && (item.name.is_empty() || !cached_names_match(&item.name, &n))
            {
                item.name = n;
            }
            if pos == 0 && self.settings.cached_paired_devices[0] == item {
                return false;
            }
            next.insert(0, item);
        } else if let Some(n) = name {
            next.insert(
                0,
                CachedPairedDevice {
                    name: n,
                    address: addr.unwrap_or_default(),
                },
            );
        } else {
            return false;
        }
        self.sync_cached_paired_devices(&next)
    }

    /// Promote (or insert) the most recently connected CarPlay phone name to index 0 so the next
    /// boot immediately displays that phone on Home Stop 0 from Frame 0.
    pub fn promote_cached_paired_device_name(&mut self, raw_name: &str) -> bool {
        self.promote_cached_paired_device(None, Some(raw_name))
    }

    /// Remove a forgotten phone from `cached_paired_devices` immediately so an immediate ignition
    /// cycle cannot resurrect a forgotten phone on the next boot.
    pub fn remove_cached_paired_device(
        &mut self,
        address: Option<&str>,
        name: Option<&str>,
    ) -> bool {
        let addr_norm = address.map(str::trim).filter(|s| !s.is_empty());
        let name_norm = name.map(str::trim).filter(|s| !s.is_empty());
        if addr_norm.is_none() && name_norm.is_none() {
            return false;
        }
        let before = self.settings.cached_paired_devices.len();
        self.settings.cached_paired_devices.retain(|d| {
            let match_addr = addr_norm
                .is_some_and(|a| !d.address.is_empty() && d.address.eq_ignore_ascii_case(a));
            let match_name = name_norm.is_some_and(|n| d.name.eq_ignore_ascii_case(n));
            !(match_addr || match_name)
        });
        if self.settings.cached_paired_devices.len() != before {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Clear all cached paired phones immediately (e.g. on `ClearPairings` or authoritative 0-phone reconcile).
    pub fn clear_cached_paired_devices(&mut self) -> bool {
        if self.settings.cached_paired_devices.is_empty() {
            return false;
        }
        self.settings.cached_paired_devices.clear();
        self.dirty = true;
        true
    }

    /// Prepare a sanitized snapshot for off-thread persistence and clear `dirty`.
    pub fn take_async_flush_snapshot(&mut self) -> Option<(PathBuf, usize, GuestSettings)> {
        if !self.dirty {
            return None;
        }
        Some(self.snapshot_for_flush())
    }

    /// Unconditionally sanitize and snapshot current settings (used for retrying a failed async
    /// write after `dirty` was already cleared on the initial attempt).
    pub fn snapshot_for_flush(&mut self) -> (PathBuf, usize, GuestSettings) {
        self.settings.sanitize();
        self.dirty = false;
        (self.dir.clone(), self.quota_bytes, self.settings.clone())
    }

    /// Atomically flush settings (`write .tmp -> fsync -> rename -> dir fsync`, `O_NOFOLLOW`).
    pub fn flush(&mut self) -> std::io::Result<bool> {
        if !self.dirty {
            return Ok(false);
        }
        self.flush_unconditional()?;
        self.dirty = false;
        Ok(true)
    }

    pub fn flush_unconditional(&mut self) -> std::io::Result<()> {
        self.settings.sanitize();
        write_settings_atomic(&self.dir, self.quota_bytes, &self.settings)?;
        self.dirty = false;
        Ok(())
    }
}

#[inline]
fn cached_names_match(a: &str, b: &str) -> bool {
    let fold = |c: char| match c {
        '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
        other => other.to_ascii_lowercase(),
    };
    let mut ai = a.trim().chars().map(fold);
    let mut bi = b.trim().chars().map(fold);
    loop {
        match (ai.next(), bi.next()) {
            (Some(ca), Some(cb)) if ca == cb => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests;
