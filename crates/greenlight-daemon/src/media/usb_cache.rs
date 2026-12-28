// SPDX-License-Identifier: GPL-3.0-or-later
//! Removable USB audio library cache and FM station metadata lookup.

use greenlight_kodo::state::{UsbDriveState, UsbTrack};
use greenlight_media::metadata::{AudioFormat, TrackMetadata};
use greenlight_media::player::MediaLibrary;
#[cfg(target_os = "linux")]
use greenlight_media::scanner::{ScannerConfig, UsbMountWatcher, scan_mount_root};
use std::sync::{Mutex, OnceLock};

#[allow(dead_code)]
pub fn lookup_fm_station(khz: u32) -> &'static str {
    match khz {
        88700 => "WERN · Wisconsin Public Radio",
        89900 => "WORT · Community Radio Madison",
        91700 => "WSUM · UW-Madison Student Radio",
        94100 => "WJJO · Solid Rock 94.1",
        96300 => "WMAD · Star Country",
        101500 => "WIBA-FM · Classic Rock",
        105500 => "WMMM · Triple M Madison",
        _ => "FM Stereo · Open Car HAL Tuner",
    }
}

#[derive(Default)]
struct CachedUsbLibrary {
    generation: u64,
    mounted_count: usize,
    library: MediaLibrary,
    #[cfg(target_os = "linux")]
    display_pairs: Vec<(String, String)>,
}

static CACHED_USB_LIBRARY: OnceLock<Mutex<CachedUsbLibrary>> = OnceLock::new();
#[cfg(target_os = "linux")]
static USB_MOUNT_WATCHER: OnceLock<Mutex<UsbMountWatcher>> = OnceLock::new();

fn usb_library_cache() -> &'static Mutex<CachedUsbLibrary> {
    CACHED_USB_LIBRARY.get_or_init(|| Mutex::new(CachedUsbLibrary::default()))
}

#[cfg(target_os = "linux")]
fn usb_mount_watcher() -> &'static Mutex<UsbMountWatcher> {
    USB_MOUNT_WATCHER
        .get_or_init(|| Mutex::new(UsbMountWatcher::new(ScannerConfig::mazda_default())))
}

#[cfg(target_os = "linux")]
fn format_track_display_label(track: &TrackMetadata) -> String {
    let title = track.title.trim();
    let artist = track.artist.trim();
    if !title.is_empty() && !artist.is_empty() && artist != "Unknown Artist" {
        format!("{artist} — {title}")
    } else if !title.is_empty() {
        title.to_string()
    } else {
        track.file_name.clone()
    }
}

#[cfg(target_os = "linux")]
fn rebuild_display_pairs(lib: &MediaLibrary) -> Vec<(String, String)> {
    lib.tracks()
        .iter()
        .map(|t| {
            (
                format_track_display_label(t),
                t.path.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// Scan mounted removable USB drives off the 60 Hz compositor thread using `greenlight-media`'s
/// fail-closed `/proc/mounts` watcher (`UsbMountWatcher`) and bounded `O_NOFOLLOW` scanner.
///
/// Strictly rejects internal CMU flash (`/dev/mmcblk*`, `/dev/mtd*`, `/dev/ubi*`). Updates the
/// shared in-memory `MediaLibrary` cache so compositor play/select calls perform ZERO disk I/O.
#[cfg(target_os = "linux")]
pub fn refresh_usb_music_cache() -> Vec<(String, String)> {
    let cfg = ScannerConfig::mazda_default();
    let delta = match usb_mount_watcher().lock() {
        Ok(mut watcher) => match watcher.poll_system_mounts() {
            Ok(d) => d,
            Err(_) => return cached_display_pairs(),
        },
        Err(_) => return cached_display_pairs(),
    };

    let Ok(mut cache) = usb_library_cache().lock() else {
        return Vec::new();
    };

    let mut changed = false;
    for removed in &delta.unmounted {
        cache.mounted_count = cache.mounted_count.saturating_sub(1);
        changed = true;
        let _ = cache.library.remove_mount(&removed.mount_point);
    }
    for added in &delta.mounted {
        cache.mounted_count = cache.mounted_count.saturating_add(1);
        changed = true;
        match scan_mount_root(&added.mount_point, &cfg) {
            Ok(report) => {
                cache
                    .library
                    .upsert_mount(added.mount_point.clone(), report.tracks);
            }
            Err(err) => {
                gl_warn!(
                    "GREENLIGHT_MEDIA_SCAN_ERR: {}: {err}",
                    added.mount_point.display()
                );
            }
        }
    }

    if changed {
        cache.generation = cache.generation.saturating_add(1);
        cache.display_pairs = rebuild_display_pairs(&cache.library);
    }
    cache.display_pairs.clone()
}

#[cfg(target_os = "linux")]
fn cached_display_pairs() -> Vec<(String, String)> {
    usb_library_cache()
        .try_lock()
        .ok()
        .map(|g| g.display_pairs.clone())
        .unwrap_or_default()
}

/// Return `(generation, tracks)` ONLY when the cached USB library generation advanced past
/// `seen_gen` (O(1) non-blocking `try_lock` safe for the 60 Hz compositor loop).
pub fn cached_usb_library_if_newer(seen_gen: u64) -> Option<(u64, Vec<TrackMetadata>)> {
    usb_library_cache().try_lock().ok().and_then(|g| {
        if g.generation > seen_gen {
            Some((g.generation, g.library.tracks().to_vec()))
        } else {
            None
        }
    })
}

/// Non-blocking Kodo UI snapshot of removable USB drive state & real `TrackMetadata` tracks (#29).
/// Returns `Some(...)` ONLY when `generation` changed since `*last_gen` so Kodo never clobbers
/// playback position on 1 Hz ticks and performs zero disk I/O on the 60 Hz compositor loop.
pub fn cached_usb_kodo_snapshot(last_gen: &mut u64) -> Option<(UsbDriveState, Vec<UsbTrack>)> {
    let g = usb_library_cache().try_lock().ok()?;
    if g.generation == *last_gen {
        return None;
    }
    *last_gen = g.generation;
    let raw_tracks = g.library.tracks();
    let state = if !raw_tracks.is_empty() {
        UsbDriveState::Ready
    } else if g.mounted_count > 0 {
        UsbDriveState::MountedEmpty
    } else {
        UsbDriveState::Unplugged
    };
    let tracks = raw_tracks
        .iter()
        .map(|t| {
            let title = if t.title.trim().is_empty() {
                t.file_name.as_str()
            } else {
                t.title.trim()
            };
            let artist = if t.artist.trim().is_empty() {
                "USB Audio"
            } else {
                t.artist.trim()
            };
            let album = if t.album.trim().is_empty() {
                "USB Drive"
            } else {
                t.album.trim()
            };
            let fmt = match t.format {
                AudioFormat::Wav => "WAV",
                AudioFormat::Flac => "FLAC",
                AudioFormat::Mp3 => "MP3",
            };
            let dur_s = ((t.duration_ms + 500) / 1000) as f32;
            UsbTrack::new(title, artist, album, fmt, dur_s, 0.0, 0.55, 1.0)
        })
        .collect();
    Some((state, tracks))
}
