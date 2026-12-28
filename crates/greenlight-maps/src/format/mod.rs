//! Compact, CRC32-Verified Binary Offline Vector Tile Pack Format (`.glmap` v1).
//!
//! Wire Layout (little-endian):
//! - Header:
//!   - `magic: [u8; 4]` = `b"GLMP"`
//!   - `format_version: u16` = `1`
//!   - `flags: u16` = `0`
//!   - `pack_version: u64` (monotonic OTA anti-rollback counter, aligned with `#4` `OtaManifest`)
//!   - `created_epoch_s: u64`
//!   - `tile_count: u32` (`<= MAX_TILES_PER_PACK`)
//!   - `region_len: u16` (`<= MAX_LABEL_BYTES`) + sanitized UTF-8 region name
//! - Tile Directory (`tile_count * 24` bytes):
//!   - `z: u8`, `reserved: [u8; 3]` (must be 0), `x: u32`, `y: u32`,
//!     `offset: u32`, `payload_len: u32`, `tile_crc32: u32`
//! - Tile Payloads (contiguous, non-overlapping, verified individually via `tile_crc32`):
//!   - `feature_count: u16` (`<= MAX_FEATURES_PER_TILE`)
//!   - For each feature:
//!     - `layer: u8`, `kind: u8`, `min_zoom: u8`, `width_hint_px: u8`
//!     - `bbox_min_x: u16`, `bbox_min_y: u16`, `bbox_max_x: u16`, `bbox_max_y: u16`
//!     - `vertex_count: u16` (`<= MAX_VERTICES_PER_FEATURE`)
//!     - `label_len: u8` (`<= MAX_LABEL_BYTES`), `reserved: u8` (`0`)
//!     - `vertices: [(u16, u16); vertex_count]` (quantized `0..=TILE_EXTENT`)
//!     - `label: [u8; label_len]` (sanitized UTF-8)
//! - Footer:
//!   - `pack_crc32: u32` = IEEE 802.3 CRC32 over all preceding bytes.
//!
//! Safety Invariants (1 GiB CMU):
//! - Whole-pack CRC32 verified BEFORE decoding directory or payloads.
//! - Per-tile CRC32 verified BEFORE decoding individual tiles.
//! - Hard ceilings on pack size, tile count, tile payload size, features, vertices, and labels.
//! - Rejects duplicate `TileId`s, overlapping/out-of-bounds offsets, unknown flags/layers,
//!   out-of-extent coordinates (`> TILE_EXTENT`), and trailing garbage bytes.

mod pack_codec;
mod tile_codec;
mod types;

pub use pack_codec::{decode_pack, encode_pack, parse_and_verify_pack_index};
pub use tile_codec::{decode_tile_payload, encode_tile_payload};
pub use types::{
    FeatureLayer, GeometryKind, MAP_PACK_FORMAT_VERSION, MAP_PACK_MAGIC, MAX_FEATURES_PER_TILE,
    MAX_LABEL_BYTES, MAX_PACK_BYTES, MAX_TILE_PAYLOAD_BYTES, MAX_TILES_PER_PACK,
    MAX_TOTAL_VERTICES_PER_TILE, MAX_VERTICES_PER_FEATURE, MapError, MapPack, TileDirectoryEntry,
    VectorFeature, VectorTile, VerifiedPackIndex, crc32_ieee, sanitize_label,
};
