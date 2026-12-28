//! Schema types, hard safety ceilings, error types, label sanitization, and CRC32 for `.glmap` v1.

use crate::geo::{TILE_EXTENT, TileId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Magic header identifying a Greenlight Offline Map Pack (`.glmap`).
pub const MAP_PACK_MAGIC: [u8; 4] = *b"GLMP";
/// Supported binary wire schema version.
pub const MAP_PACK_FORMAT_VERSION: u16 = 1;
/// Hard ceiling on a single regional map tile pack loaded into RAM (16 MiB).
pub const MAX_PACK_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling on tiles per regional pack.
pub const MAX_TILES_PER_PACK: usize = 4_096;
/// Hard ceiling on one tile's binary payload (512 KiB).
pub const MAX_TILE_PAYLOAD_BYTES: usize = 512 * 1024;
/// Hard ceiling on vector features inside a single tile.
pub const MAX_FEATURES_PER_TILE: usize = 2_048;
/// Hard ceiling on vertices inside a single vector feature.
pub const MAX_VERTICES_PER_FEATURE: usize = 512;
/// Hard ceiling on total vertices across all features in one tile.
pub const MAX_TOTAL_VERTICES_PER_TILE: usize = 16_384;
/// Hard ceiling on sanitized UTF-8 label / region string length in bytes.
pub const MAX_LABEL_BYTES: usize = 64;

pub(super) const HEADER_FIXED_BYTES: usize = 4 + 2 + 2 + 8 + 8 + 4 + 2;
pub(super) const DIR_ENTRY_BYTES: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapError {
    Io(String),
    PackTooLarge {
        size: usize,
        max: usize,
    },
    Truncated,
    InvalidMagic,
    UnsupportedVersion(u16),
    NonZeroReserved,
    PackCrcMismatch {
        expected: u32,
        actual: u32,
    },
    TileCrcMismatch {
        tile: TileId,
        expected: u32,
        actual: u32,
    },
    InvalidTileId {
        z: u8,
        x: u32,
        y: u32,
    },
    DuplicateTile(TileId),
    InvalidTileSlice(TileId),
    LimitExceeded(&'static str),
    InvalidFeature(&'static str),
    InvalidUtf8,
    TrailingBytes(usize),
    PermissionDenied(&'static str),
    RollbackRejected {
        current_version: u64,
        candidate_version: u64,
    },
    InvalidRoute(&'static str),
    TurnByTurnOwnedByCarPlay,
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "map I/O error: {msg}"),
            Self::PackTooLarge { size, max } => {
                write!(f, "map pack size {size} exceeds hard ceiling {max}")
            }
            Self::Truncated => write!(f, "truncated map pack"),
            Self::InvalidMagic => write!(f, "invalid map pack magic (expected GLMP)"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported map pack version {v}"),
            Self::NonZeroReserved => write!(f, "non-zero reserved header or directory bytes"),
            Self::PackCrcMismatch { expected, actual } => {
                write!(
                    f,
                    "pack CRC32 mismatch: expected 0x{expected:08X}, got 0x{actual:08X}"
                )
            }
            Self::TileCrcMismatch {
                tile,
                expected,
                actual,
            } => write!(
                f,
                "tile {}/{}/{} CRC32 mismatch: expected 0x{expected:08X}, got 0x{actual:08X}",
                tile.z, tile.x, tile.y
            ),
            Self::InvalidTileId { z, x, y } => write!(f, "invalid tile id {z}/{x}/{y}"),
            Self::DuplicateTile(t) => write!(f, "duplicate tile {}/{}/{}", t.z, t.x, t.y),
            Self::InvalidTileSlice(t) => {
                write!(f, "invalid tile payload slice {}/{}/{}", t.z, t.x, t.y)
            }
            Self::LimitExceeded(what) => write!(f, "map pack safety limit exceeded: {what}"),
            Self::InvalidFeature(what) => write!(f, "invalid vector feature: {what}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 label or region string"),
            Self::TrailingBytes(n) => write!(f, "unexpected {n} trailing bytes in map pack"),
            Self::PermissionDenied(what) => write!(f, "map loader security policy denied: {what}"),
            Self::RollbackRejected {
                current_version,
                candidate_version,
            } => write!(
                f,
                "OTA map rollback rejected: candidate v{candidate_version} < active v{current_version}"
            ),
            Self::InvalidRoute(what) => write!(f, "invalid navigation route: {what}"),
            Self::TurnByTurnOwnedByCarPlay => {
                write!(f, "turn-by-turn guidance is currently owned by CarPlay")
            }
        }
    }
}

impl std::error::Error for MapError {}

/// Renderable semantic map layer ordered back-to-front for Kodo GLES2 / CPU rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum FeatureLayer {
    Water = 0,
    Park = 1,
    Road = 2,
    Arterial = 3,
    RouteOverlay = 4,
    Label = 5,
}

impl FeatureLayer {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Water),
            1 => Some(Self::Park),
            2 => Some(Self::Road),
            3 => Some(Self::Arterial),
            4 => Some(Self::RouteOverlay),
            5 => Some(Self::Label),
            _ => None,
        }
    }
}

/// Geometric primitive type for a [`VectorFeature`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum GeometryKind {
    Point = 0,
    Polyline = 1,
    Polygon = 2,
}

impl GeometryKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Point),
            1 => Some(Self::Polyline),
            2 => Some(Self::Polygon),
            _ => None,
        }
    }
}

/// One vector feature inside a quantized tile (`0..=TILE_EXTENT`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VectorFeature {
    pub layer: FeatureLayer,
    pub kind: GeometryKind,
    pub min_zoom: u8,
    pub width_hint_px: u8,
    pub bbox_min: (u16, u16),
    pub bbox_max: (u16, u16),
    pub vertices: Vec<(u16, u16)>,
    pub label: Option<String>,
}

impl VectorFeature {
    /// Construct a validated vector feature, automatically computing its local AABB and
    /// sanitizing its optional label.
    pub fn new(
        layer: FeatureLayer,
        kind: GeometryKind,
        min_zoom: u8,
        width_hint_px: u8,
        vertices: Vec<(u16, u16)>,
        label: Option<&str>,
    ) -> Result<Self, MapError> {
        let min_verts = match kind {
            GeometryKind::Point => 1,
            GeometryKind::Polyline => 2,
            GeometryKind::Polygon => 3,
        };
        if vertices.len() < min_verts {
            return Err(MapError::InvalidFeature(
                "insufficient vertices for geometry kind",
            ));
        }
        if vertices.len() > MAX_VERTICES_PER_FEATURE {
            return Err(MapError::LimitExceeded("MAX_VERTICES_PER_FEATURE"));
        }
        let mut min_x = u16::MAX;
        let mut min_y = u16::MAX;
        let mut max_x = 0u16;
        let mut max_y = 0u16;
        for &(x, y) in &vertices {
            if x > TILE_EXTENT || y > TILE_EXTENT {
                return Err(MapError::InvalidFeature("vertex exceeds TILE_EXTENT"));
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let sanitized_label = label.and_then(sanitize_label);
        Ok(Self {
            layer,
            kind,
            min_zoom,
            width_hint_px,
            bbox_min: (min_x, min_y),
            bbox_max: (max_x, max_y),
            vertices,
            label: sanitized_label,
        })
    }
}

/// Decoded vector tile containing bounded geometry features.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VectorTile {
    pub id: TileId,
    pub features: Vec<VectorFeature>,
}

/// Regional offline vector tile pack metadata + tile map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapPack {
    pub region_name: String,
    /// Monotonic version counter aligned with `#4` `OtaManifest.version_code`.
    pub pack_version: u64,
    pub created_epoch_s: u64,
    pub tiles: BTreeMap<TileId, VectorTile>,
}

/// Verified directory metadata for a single tile inside a `.glmap` binary (enables lazy
/// per-tile decoding inside a bounded LRU cache without parsing unused tiles).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileDirectoryEntry {
    pub id: TileId,
    pub offset: usize,
    pub payload_len: usize,
    pub tile_crc32: u32,
}

/// Verified pack header + tile directory parsed after whole-pack CRC32 verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPackIndex {
    pub region_name: String,
    pub pack_version: u64,
    pub created_epoch_s: u64,
    pub entries: BTreeMap<TileId, TileDirectoryEntry>,
}

/// Strip ASCII/Unicode control characters and truncate cleanly on a UTF-8 char boundary to
/// `<= MAX_LABEL_BYTES`.
pub fn sanitize_label(raw: &str) -> Option<String> {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch == '\0' {
            break;
        }
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_LABEL_BYTES {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Standard IEEE 802.3 CRC32 (`0xEDB8_8320` reflected polynomial), zero external crates.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}
