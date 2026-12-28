//! Bounded, Symlink-Safe Offline Vector Tile Store & Atomic OTA Map Pack Loader.
//!
//! Safety & Embedded CMU Invariants:
//! - Strictly bounds pack file reads (`<= max_pack_bytes <= MAX_PACK_BYTES = 16 MiB`); never
//!   calls unbounded `fs::read()`.
//! - Defends against path traversal (`..`), intermediate prefix symlinks, leaf symlinks, and
//!   FIFO/device-node blocking using `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` + `fstat` (`S_IFREG`).
//! - Bounded LRU decoded-tile cache (`max_cached_tiles`, default 64) keeps RAM strictly capped
//!   on the 1 GiB CMU across long highway drives.
//! - Atomic OTA hot-swap (`apply_ota_pack_bytes` / `apply_ota_pack_file`) verifies whole-pack
//!   CRC32, every per-tile CRC32, feature schema validity, and monotonic anti-rollback
//!   `pack_version` BEFORE swapping active map state (aligned with `#4` `OtaAssetKind::OsmTiles`).

mod secure_io;

pub use secure_io::{
    DEFAULT_ALLOWED_MAP_ROOTS, DEFAULT_MAX_CACHED_TILES, MAX_CACHED_TILES_HARD_CAP, OtaSwapPolicy,
    TileStoreConfig, read_pack_file_secure,
};

use crate::format::{
    MapError, VectorTile, VerifiedPackIndex, crc32_ieee, decode_tile_payload,
    parse_and_verify_pack_index,
};
use crate::geo::{GeoBounds, GeoCoord, TileId, tile_bounds};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone)]
struct CachedTile {
    tile: VectorTile,
    last_used_tick: u64,
}

/// Bounded-RAM, CRC32-verified offline vector tile store with atomic OTA hot-swap.
#[derive(Debug)]
pub struct TileStore {
    pack_bytes: Vec<u8>,
    index: VerifiedPackIndex,
    available_zooms: Vec<u8>,
    cache: BTreeMap<TileId, CachedTile>,
    max_cached_tiles: usize,
    access_tick: u64,
    cache_hits: u64,
    cache_misses: u64,
    cache_evictions: u64,
    ota_swaps_applied: u64,
}

impl TileStore {
    /// Load and verify a `.glmap` pack from memory.
    pub fn from_pack_bytes(bytes: Vec<u8>, max_cached_tiles: usize) -> Result<Self, MapError> {
        let index = parse_and_verify_pack_index(&bytes)?;
        let available_zooms = collect_sorted_zooms(&index);
        Ok(Self {
            pack_bytes: bytes,
            index,
            available_zooms,
            cache: BTreeMap::new(),
            max_cached_tiles: max_cached_tiles.clamp(1, MAX_CACHED_TILES_HARD_CAP),
            access_tick: 0,
            cache_hits: 0,
            cache_misses: 0,
            cache_evictions: 0,
            ota_swaps_applied: 0,
        })
    }

    /// Securely load and verify a `.glmap` pack from disk.
    pub fn from_file(path: &Path, cfg: &TileStoreConfig) -> Result<Self, MapError> {
        let bytes = read_pack_file_secure(path, cfg)?;
        Self::from_pack_bytes(bytes, cfg.effective_max_cached_tiles())
    }

    pub fn region_name(&self) -> &str {
        &self.index.region_name
    }

    pub fn pack_version(&self) -> u64 {
        self.index.pack_version
    }

    pub fn created_epoch_s(&self) -> u64 {
        self.index.created_epoch_s
    }

    pub fn tile_count(&self) -> usize {
        self.index.entries.len()
    }

    pub fn available_zooms(&self) -> &[u8] {
        &self.available_zooms
    }

    /// Geographic bounding box spanned by the tiles inside this pack (preferring the highest
    /// available zoom level so overview centering matches the pack's finest coverage).
    pub fn pack_bounds(&self) -> Option<GeoBounds> {
        let target_z = self.available_zooms.last().copied()?;
        let mut south = f64::INFINITY;
        let mut west = f64::INFINITY;
        let mut north = f64::NEG_INFINITY;
        let mut east = f64::NEG_INFINITY;
        let mut found = false;
        for &id in self.index.entries.keys() {
            if id.z != target_z {
                continue;
            }
            let b = tile_bounds(id);
            south = south.min(b.south_lat);
            west = west.min(b.west_lon);
            north = north.max(b.north_lat);
            east = east.max(b.east_lon);
            found = true;
        }
        if !found {
            return None;
        }
        GeoBounds::new(south, west, north, east)
    }

    /// Geographic center of the installed pack's real tile bounds (used for honest No-GPS overview
    /// centering — never falls back to a hardcoded demo city or `(0, 0)` Null Island!).
    pub fn pack_center(&self) -> Option<GeoCoord> {
        let b = self.pack_bounds()?;
        GeoCoord::new(
            (b.south_lat + b.north_lat) * 0.5,
            (b.west_lon + b.east_lon) * 0.5,
        )
    }

    pub fn cached_tile_count(&self) -> usize {
        self.cache.len()
    }

    pub fn cache_hits(&self) -> u64 {
        self.cache_hits
    }

    pub fn cache_misses(&self) -> u64 {
        self.cache_misses
    }

    pub fn cache_evictions(&self) -> u64 {
        self.cache_evictions
    }

    pub fn ota_swaps_applied(&self) -> u64 {
        self.ota_swaps_applied
    }

    pub fn contains_tile(&self, id: TileId) -> bool {
        self.index.entries.contains_key(&id)
    }

    /// Choose the closest available zoom stored in this pack to `requested_zoom` (preferring
    /// exact match, then nearest lower/equal zoom, then nearest higher zoom).
    pub fn best_available_zoom(&self, requested_zoom: u8) -> Option<u8> {
        if self.available_zooms.is_empty() {
            return None;
        }
        if self.available_zooms.contains(&requested_zoom) {
            return Some(requested_zoom);
        }
        self.available_zooms
            .iter()
            .copied()
            .min_by_key(|&z| (z.abs_diff(requested_zoom), u8::from(z > requested_zoom)))
    }

    /// Verify every single tile's individual CRC32 and geometry schema eagerly.
    pub fn verify_all_tiles(&self) -> Result<(), MapError> {
        verify_all_tiles_in_buffer(&self.pack_bytes, &self.index)
    }

    /// Atomically hot-swap the active tile store with a freshly downloaded OTA `.glmap` pack
    /// (`#4` `OtaAssetKind::OsmTiles`).
    ///
    /// Performs full whole-pack CRC32, monotonic anti-rollback version check, and eager per-tile
    /// CRC32 + schema verification BEFORE mutating `self`. On any error, the existing active map
    /// stays 100% untouched.
    pub fn apply_ota_pack_bytes(
        &mut self,
        bytes: Vec<u8>,
        policy: OtaSwapPolicy,
    ) -> Result<u64, MapError> {
        let candidate_index = parse_and_verify_pack_index(&bytes)?;
        let current = self.index.pack_version;
        let candidate = candidate_index.pack_version;
        if candidate < current || (policy.require_strictly_newer && candidate <= current) {
            return Err(MapError::RollbackRejected {
                current_version: current,
                candidate_version: candidate,
            });
        }
        verify_all_tiles_in_buffer(&bytes, &candidate_index)?;

        let zooms = collect_sorted_zooms(&candidate_index);
        self.pack_bytes = bytes;
        self.index = candidate_index;
        self.available_zooms = zooms;
        self.cache.clear();
        self.ota_swaps_applied = self.ota_swaps_applied.saturating_add(1);
        Ok(candidate)
    }

    /// Securely read an OTA `.glmap` pack from disk and atomically swap it into the active store.
    pub fn apply_ota_pack_file(
        &mut self,
        path: &Path,
        cfg: &TileStoreConfig,
        policy: OtaSwapPolicy,
    ) -> Result<u64, MapError> {
        let bytes = read_pack_file_secure(path, cfg)?;
        self.apply_ota_pack_bytes(bytes, policy)
    }

    /// Read-only cache lookup (zero allocations, zero mutation).
    pub fn peek_cached_tile(&self, id: TileId) -> Option<&VectorTile> {
        self.cache.get(&id).map(|c| &c.tile)
    }

    /// Fetch a decoded tile from the bounded LRU cache, decoding & CRC32-verifying on cache miss.
    pub fn get_or_load_tile(&mut self, id: TileId) -> Result<Option<&VectorTile>, MapError> {
        if !self.index.entries.contains_key(&id) {
            return Ok(None);
        }

        self.access_tick = self.access_tick.saturating_add(1);
        let tick = self.access_tick;

        if self.cache.contains_key(&id) {
            self.cache_hits = self.cache_hits.saturating_add(1);
            if let Some(entry) = self.cache.get_mut(&id) {
                entry.last_used_tick = tick;
            }
            return Ok(self.cache.get(&id).map(|c| &c.tile));
        }

        self.cache_misses = self.cache_misses.saturating_add(1);
        let dir_entry = self.index.entries[&id];
        let slice = &self.pack_bytes[dir_entry.offset..dir_entry.offset + dir_entry.payload_len];
        let actual_crc = crc32_ieee(slice);
        if actual_crc != dir_entry.tile_crc32 {
            return Err(MapError::TileCrcMismatch {
                tile: id,
                expected: dir_entry.tile_crc32,
                actual: actual_crc,
            });
        }
        let tile = decode_tile_payload(id, slice)?;

        if self.cache.len() >= self.max_cached_tiles
            && let Some((&evict_id, _)) = self
                .cache
                .iter()
                .min_by_key(|(_, cached)| cached.last_used_tick)
        {
            self.cache.remove(&evict_id);
            self.cache_evictions = self.cache_evictions.saturating_add(1);
        }

        self.cache.insert(
            id,
            CachedTile {
                tile,
                last_used_tick: tick,
            },
        );
        Ok(self.cache.get(&id).map(|c| &c.tile))
    }

    /// Pre-decode all tiles matching `zoom` (up to `max_cached_tiles`) so the 60 fps render loop
    /// achieves 100% cache hits with zero frame allocations from frame 0.
    pub fn preload_zoom(&mut self, zoom: u8) -> Result<usize, MapError> {
        let ids: Vec<TileId> = self
            .index
            .entries
            .keys()
            .copied()
            .filter(|id| id.z == zoom)
            .take(self.max_cached_tiles)
            .collect();
        let mut loaded = 0usize;
        for id in ids {
            if self.get_or_load_tile(id)?.is_some() {
                loaded += 1;
            }
        }
        Ok(loaded)
    }
}

fn collect_sorted_zooms(index: &VerifiedPackIndex) -> Vec<u8> {
    let set: BTreeSet<u8> = index.entries.keys().map(|id| id.z).collect();
    set.into_iter().collect()
}

fn verify_all_tiles_in_buffer(bytes: &[u8], index: &VerifiedPackIndex) -> Result<(), MapError> {
    for (&id, entry) in &index.entries {
        let slice = &bytes[entry.offset..entry.offset + entry.payload_len];
        let actual_crc = crc32_ieee(slice);
        if actual_crc != entry.tile_crc32 {
            return Err(MapError::TileCrcMismatch {
                tile: id,
                expected: entry.tile_crc32,
                actual: actual_crc,
            });
        }
        let _ = decode_tile_payload(id, slice)?;
    }
    Ok(())
}
