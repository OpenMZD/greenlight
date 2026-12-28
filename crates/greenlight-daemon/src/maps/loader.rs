// SPDX-License-Identifier: GPL-3.0-or-later
//! Background `.glmap` pack discovery, root-anchored security policy, and loader worker thread.

use greenlight_maps::{
    DEFAULT_ALLOWED_MAP_ROOTS, GeoCoord, MADISON_CAPITOL_COORD, TileStore, TileStoreConfig,
    build_madison_isthmus_store,
};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

const MAP_RESCAN_INTERVAL: Duration = Duration::from_secs(3);

pub(super) enum MapLoaderCmd {
    Rescan(u64),
    LoadExplicitPath(PathBuf, u64),
    LoadBenchMadisonFixture(u64),
    UnloadPack(u64),
}

pub(super) struct LoadedPackPayload {
    pub(super) epoch: u64,
    pub(super) store: Option<TileStore>,
    pub(super) region: String,
    pub(super) center: Option<GeoCoord>,
}

/// Build the hardened [`TileStoreConfig`] anchored to allowed map roots (plus an optional validated
/// `GREENLIGHT_MAPS_DIR` override for dev/test harnesses). Never accepts relative paths, `..`,
/// symlinks, or internal flash (`/dev/mmcblk*`/`/dev/mtd*`) roots.
pub fn build_map_store_config() -> TileStoreConfig {
    let mut roots: Vec<PathBuf> = DEFAULT_ALLOWED_MAP_ROOTS
        .iter()
        .map(PathBuf::from)
        .collect();
    if let Ok(extra) = std::env::var("GREENLIGHT_MAPS_DIR") {
        let p = PathBuf::from(extra.trim());
        if is_safe_extra_map_root(&p) && !roots.contains(&p) {
            roots.insert(0, p);
        }
    }
    TileStoreConfig {
        allowed_pack_roots: roots,
        enforce_allowed_roots: true,
        ..TileStoreConfig::mazda_default()
    }
}

fn is_safe_extra_map_root(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    let s = path.to_string_lossy();
    !(s.starts_with("/dev/") || s.starts_with("/proc/") || s.starts_with("/sys/"))
}

/// Discover the newest highest-version valid `.glmap` pack inside `cfg.allowed_pack_roots`
/// without following symlinks and strictly bounded by `TileStore::from_file` (dual-CRC32 + `16 MiB`
/// ceiling + `openat(O_DIRECTORY|O_NOFOLLOW)` root containment).
pub fn discover_best_glmap_pack(cfg: &TileStoreConfig) -> Option<(PathBuf, TileStore)> {
    let mut best: Option<(u64, PathBuf, TileStore)> = None;
    for root in &cfg.allowed_pack_roots {
        let Ok(meta) = std::fs::symlink_metadata(root) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut candidates: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten().take(64) {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("glmap") {
                continue;
            }
            if let Ok(m) = std::fs::symlink_metadata(&p)
                && m.file_type().is_file()
            {
                candidates.push(p);
            }
        }
        candidates.sort();
        for path in candidates {
            match TileStore::from_file(&path, cfg) {
                Ok(mut store) => {
                    let ver = store.pack_version();
                    let replace = best
                        .as_ref()
                        .map(|(best_v, _, _)| ver > *best_v)
                        .unwrap_or(true);
                    if replace {
                        // Pre-decode primary zoom tiles off the 60 Hz render thread so frame 0 has 0 allocs!
                        if let Some(&hi_z) = store.available_zooms().last() {
                            let _ = store.preload_zoom(hi_z);
                        }
                        best = Some((ver, path, store));
                    }
                }
                Err(e) => {
                    gl_warn!("GREENLIGHT_MAPS_SKIP: {} ({e})", path.display());
                }
            }
        }
    }
    best.map(|(_, path, store)| (path, store))
}

fn publish_store(
    epoch: u64,
    store: TileStore,
    fallback_center: Option<GeoCoord>,
    ev_tx: &SyncSender<LoadedPackPayload>,
) {
    let region = store.region_name().to_string();
    let center = store.pack_center().or(fallback_center);
    let _ = ev_tx.try_send(LoadedPackPayload {
        epoch,
        store: Some(store),
        region,
        center,
    });
}

fn try_discover_and_publish(
    cfg: &TileStoreConfig,
    loader_epoch: &AtomicU64,
    epoch: u64,
    exact_match: bool,
    ev_tx: &SyncSender<LoadedPackPayload>,
) -> bool {
    let Some((path, store)) = discover_best_glmap_pack(cfg) else {
        return false;
    };
    let current = loader_epoch.load(Ordering::Acquire);
    let epoch_ok = if exact_match {
        current == epoch
    } else {
        current <= epoch
    };
    if !epoch_ok {
        return false;
    }
    gl_log!("GREENLIGHT_MAPS_DISCOVERED: {}", path.display());
    publish_store(epoch, store, None, ev_tx);
    true
}

pub(super) fn run_loader_worker(
    cfg: TileStoreConfig,
    loader_epoch: Arc<AtomicU64>,
    cmd_rx: Receiver<MapLoaderCmd>,
    ev_tx: SyncSender<LoadedPackPayload>,
) {
    let init_epoch = loader_epoch.load(Ordering::Acquire);
    let mut loaded = try_discover_and_publish(&cfg, &loader_epoch, init_epoch, true, &ev_tx);

    let mut next_rescan = Instant::now() + MAP_RESCAN_INTERVAL;
    loop {
        let wait = if !loaded {
            next_rescan
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250))
        } else {
            Duration::from_millis(500)
        };
        match cmd_rx.recv_timeout(wait) {
            Ok(MapLoaderCmd::Rescan(epoch)) => {
                if try_discover_and_publish(&cfg, &loader_epoch, epoch, false, &ev_tx) {
                    loaded = true;
                }
                next_rescan = Instant::now() + MAP_RESCAN_INTERVAL;
            }
            Ok(MapLoaderCmd::LoadExplicitPath(path, epoch)) => {
                match TileStore::from_file(&path, &cfg) {
                    Ok(mut store) => {
                        if loader_epoch.load(Ordering::Acquire) <= epoch {
                            if let Some(&hi_z) = store.available_zooms().last() {
                                let _ = store.preload_zoom(hi_z);
                            }
                            publish_store(epoch, store, None, &ev_tx);
                            loaded = true;
                        }
                    }
                    Err(e) => {
                        gl_warn!("GREENLIGHT_MAPS_LOAD_ERR: {} ({e})", path.display());
                    }
                }
            }
            Ok(MapLoaderCmd::LoadBenchMadisonFixture(epoch)) => {
                match build_madison_isthmus_store(1) {
                    Ok(mut store) => {
                        if loader_epoch.load(Ordering::Acquire) <= epoch {
                            if let Some(&hi_z) = store.available_zooms().last() {
                                let _ = store.preload_zoom(hi_z);
                            }
                            publish_store(epoch, store, Some(MADISON_CAPITOL_COORD), &ev_tx);
                            loaded = true;
                        }
                    }
                    Err(e) => {
                        gl_warn!("GREENLIGHT_MAPS_FIXTURE_ERR: {e}");
                    }
                }
            }
            Ok(MapLoaderCmd::UnloadPack(_epoch)) => {
                loaded = false;
                next_rescan = Instant::now() + Duration::from_secs(60);
            }
            Err(RecvTimeoutError::Timeout) => {
                if !loaded && Instant::now() >= next_rescan {
                    next_rescan = Instant::now() + MAP_RESCAN_INTERVAL;
                    let scan_epoch = loader_epoch.load(Ordering::Acquire);
                    if try_discover_and_publish(&cfg, &loader_epoch, scan_epoch, true, &ev_tx) {
                        loaded = true;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}
