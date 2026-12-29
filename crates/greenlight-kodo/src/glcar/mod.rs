// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! Generic compact binary 3D vehicle pack (`.glcar`) loader, validator, and directory discovery.
//!
//! Zero external crate dependencies and zero `unsafe` code: designed for safe runtime loading
//! of both the bundled default vehicle pack and user-supplied packs under `/mzd-boot/persist/models/`.

mod parser;

#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;

pub use parser::{
    discover_user_glcar_packs, list_available_glcar_packs, load_glcar_from_bytes,
    load_glcar_from_file,
};

/// 8-byte binary magic prefix identifying `GLCAR1` vehicle packs.
pub const GLCAR_MAGIC: [u8; 8] = *b"GLCAR1\0\0";
/// Supported binary format version.
pub const GLCAR_VERSION: u32 = 1;
/// Fixed little-endian header size in bytes (16-byte aligned).
pub const GLCAR_HEADER_BYTES: usize = 304;
/// Hard GLES2 `GL_UNSIGNED_SHORT` vertex count cap.
pub const GLCAR_MAX_VERTICES: usize = 65_535;
/// Hard Vivante GC2000 triangle count cap.
pub const GLCAR_MAX_TRIS: usize = 16_384;
/// Hard index count cap (`GLCAR_MAX_TRIS * 3`).
pub const GLCAR_MAX_INDICES: usize = GLCAR_MAX_TRIS * 3;
/// Hard on-disk `.glcar` file size limit (512 KiB) protecting embedded RAM.
pub const MAX_GLCAR_FILE_BYTES: usize = 512 * 1024;
/// Maximum number of user-supplied `.glcar` packs surfaced from persistent storage.
pub const MAX_USER_GLCAR_PACKS: usize = 64;
/// Default on-device persistent directory scanned for community `.glcar` packs.
pub const DEFAULT_USER_MODELS_DIR: &str = "/mzd-boot/persist/models";

/// Semantic material ID: stealth obsidian vehicle body shell.
pub const MAT_BODY: u8 = 0;
/// Semantic material ID: greenhouse glass panes.
pub const MAT_GLASS: u8 = 1;
/// Semantic material ID: dark matte trim (tires, wheel wells, grille recess, diffuser, B-pillar).
pub const MAT_TRIM_DARK: u8 = 2;
/// Semantic material ID: metallic accent (alloy spokes/rims, chrome trim, emblem, exhaust tips).
pub const MAT_METAL_ACCENT: u8 = 3;
/// Semantic material ID: front headlamp DRL / projector (`u_headlight`).
pub const MAT_LAMP_HEADLIGHT: u8 = 4;
/// Semantic material ID: rear taillight LED blades / rings (`u_taillight` + `u_brake`).
pub const MAT_LAMP_TAILLIGHT: u8 = 5;
/// Semantic material ID: high-mount center stop lamp (`u_brake`).
pub const MAT_LAMP_CHMSL: u8 = 6;
/// Semantic material ID: front fog lamp (`u_fog`).
pub const MAT_LAMP_FOG: u8 = 7;
/// Semantic material ID: dark ruby rear taillight lens housing.
pub const MAT_LAMP_TAIL_HOUSING: u8 = 8;
/// Semantic material ID: clear rear reverse-lamp prism.
pub const MAT_LAMP_REVERSE: u8 = 9;
/// Semantic material ID: outer headlamp lens contour.
pub const MAT_LAMP_HEAD_LENS: u8 = 10;
/// Semantic material ID: amber side marker.
pub const MAT_LAMP_AMBER_MARKER: u8 = 11;
/// Semantic material ID: architectural character / window-outline feature-line ribbon.
pub const MAT_FEATURE_LINE: u8 = 12;
/// Highest valid semantic material ID.
pub const GLCAR_MAX_MAT_ID: u8 = 12;
/// Highest valid wheel tag (`0` = chassis, `1` = FL, `2` = FR, `3` = RL, `4` = RR).
pub const GLCAR_MAX_WHEEL_ID: u8 = 4;
/// Per-vertex flag bit 0: vertex belongs to an architectural `feature_line` ribbon.
pub const VERT_FLAG_FEATURE_LINE: u16 = 1 << 0;
/// Per-vertex flag bit 1: vertex lies on the `-side` outer edge of a feathered `feature_line` ribbon.
pub const VERT_FLAG_FEATURE_EDGE_NEG: u16 = 1 << 1;
/// Per-vertex flag bit 2: vertex lies on the `+side` outer edge of a feathered `feature_line` ribbon.
pub const VERT_FLAG_FEATURE_EDGE_POS: u16 = 1 << 2;
/// Union of all defined `GLCAR1` vertex flag bits.
pub const VERT_FLAG_VALID_MASK: u16 =
    VERT_FLAG_FEATURE_LINE | VERT_FLAG_FEATURE_EDGE_NEG | VERT_FLAG_FEATURE_EDGE_POS;

/// Validate `GLCAR1` vertex flag bits (fail-closed on unknown bits or conflicting edge-side tags).
#[inline]
pub const fn is_valid_vertex_flags(flags: u16) -> bool {
    if (flags & !VERT_FLAG_VALID_MASK) != 0 {
        return false;
    }
    let edge_bits = flags & (VERT_FLAG_FEATURE_EDGE_NEG | VERT_FLAG_FEATURE_EDGE_POS);
    if edge_bits != 0 {
        if (flags & VERT_FLAG_FEATURE_LINE) == 0 {
            return false;
        }
        if edge_bits == (VERT_FLAG_FEATURE_EDGE_NEG | VERT_FLAG_FEATURE_EDGE_POS) {
            return false;
        }
    }
    true
}

/// Lamp bloom anchor index: front-left headlamp.
pub const LAMP_ANCHOR_FRONT_L: usize = 0;
/// Lamp bloom anchor index: front-right headlamp.
pub const LAMP_ANCHOR_FRONT_R: usize = 1;
/// Lamp bloom anchor index: rear-left taillight.
pub const LAMP_ANCHOR_REAR_L: usize = 2;
/// Lamp bloom anchor index: rear-right taillight.
pub const LAMP_ANCHOR_REAR_R: usize = 3;
/// Lamp bloom anchor index: front-left fog lamp.
pub const LAMP_ANCHOR_FOG_L: usize = 4;
/// Lamp bloom anchor index: front-right fog lamp.
pub const LAMP_ANCHOR_FOG_R: usize = 5;
/// Lamp bloom anchor index: center high-mount stop lamp (CHMSL).
pub const LAMP_ANCHOR_CHMSL: usize = 6;

/// Valid mask bit for `LAMP_ANCHOR_FRONT_L`.
pub const LAMP_MASK_FRONT_L: u32 = 1 << LAMP_ANCHOR_FRONT_L;
/// Valid mask bit for `LAMP_ANCHOR_FRONT_R`.
pub const LAMP_MASK_FRONT_R: u32 = 1 << LAMP_ANCHOR_FRONT_R;
/// Valid mask bit for `LAMP_ANCHOR_REAR_L`.
pub const LAMP_MASK_REAR_L: u32 = 1 << LAMP_ANCHOR_REAR_L;
/// Valid mask bit for `LAMP_ANCHOR_REAR_R`.
pub const LAMP_MASK_REAR_R: u32 = 1 << LAMP_ANCHOR_REAR_R;
/// Valid mask bit for `LAMP_ANCHOR_FOG_L`.
pub const LAMP_MASK_FOG_L: u32 = 1 << LAMP_ANCHOR_FOG_L;
/// Valid mask bit for `LAMP_ANCHOR_FOG_R`.
pub const LAMP_MASK_FOG_R: u32 = 1 << LAMP_ANCHOR_FOG_R;
/// Valid mask bit for `LAMP_ANCHOR_CHMSL`.
pub const LAMP_MASK_CHMSL: u32 = 1 << LAMP_ANCHOR_CHMSL;
/// Union of all defined lamp bloom anchor bits (`0..=6`).
pub const LAMP_MASK_VALID_BITS: u32 = 0x7F;

/// Shipped default 2014-2018 Mazda3 BM/BN Hatchback `.glcar` binary asset.
pub const BUNDLED_DEFAULT_GLCAR_BYTES: &[u8] =
    include_bytes!("../../assets/vehicles/mazda3-bm-hatch.glcar");

/// Decode and validate the bundled default `mazda3-bm-hatch` vehicle pack.
pub fn bundled_default_glcar() -> Result<GlCarMesh, GlCarError> {
    load_glcar_from_bytes(BUNDLED_DEFAULT_GLCAR_BYTES)
}

/// Validation or I/O error returned when loading a `.glcar` pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlCarError {
    /// Failed opening or reading the `.glcar` file from disk.
    Io(String),
    /// Rejected symlink or non-regular file path.
    UnsafeFilePath,
    /// File exceeded `MAX_GLCAR_FILE_BYTES`.
    FileTooLarge { len: usize, max: usize },
    /// Input buffer was shorter than the 304-byte header or declared payload length.
    Truncated { actual: usize, expected: usize },
    /// Input buffer had unexpected trailing bytes beyond declared payload length.
    TrailingBytes { actual: usize, expected: usize },
    /// First 8 bytes did not match `GLCAR_MAGIC`.
    InvalidMagic,
    /// Format version field did not match `GLCAR_VERSION`.
    UnsupportedVersion(u32),
    /// IEEE CRC32 checksum over bytes `16..` did not match header field `12..16`.
    CrcMismatch { expected: u32, actual: u32 },
    /// Header string (`id` or `display_name`) was empty, invalid UTF-8, or malformed.
    InvalidHeaderString(&'static str),
    /// Numeric header field was non-finite or outside valid physical bounds.
    InvalidHeaderValue(&'static str),
    /// Vertex or index count violated GC2000 limits or triangle alignment.
    InvalidCounts { vertex_count: u32, index_count: u32 },
    /// Vertex attribute (`mat_id`, `wheel_id`, or `flags`) was out of range.
    InvalidVertexAttribute {
        vertex_index: usize,
        field: &'static str,
        value: u16,
    },
    /// Triangle index referenced a vertex at or beyond `vertex_count`.
    IndexOutOfBounds {
        index_offset: usize,
        index_value: u16,
        vertex_count: usize,
    },
}

impl fmt::Display for GlCarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "glcar I/O error: {msg}"),
            Self::UnsafeFilePath => write!(f, "glcar file must be a regular non-symlink file"),
            Self::FileTooLarge { len, max } => {
                write!(f, "glcar file size {len} exceeds maximum {max} bytes")
            }
            Self::Truncated { actual, expected } => {
                write!(
                    f,
                    "glcar buffer truncated: got {actual}, expected {expected} bytes"
                )
            }
            Self::TrailingBytes { actual, expected } => {
                write!(
                    f,
                    "glcar buffer has trailing bytes: got {actual}, expected {expected}"
                )
            }
            Self::InvalidMagic => write!(f, "glcar magic header mismatch"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported glcar version {v}"),
            Self::CrcMismatch { expected, actual } => {
                write!(
                    f,
                    "glcar CRC32 mismatch: header 0x{expected:08x} != 0x{actual:08x}"
                )
            }
            Self::InvalidHeaderString(field) => write!(f, "invalid glcar header string '{field}'"),
            Self::InvalidHeaderValue(field) => write!(f, "invalid glcar header value '{field}'"),
            Self::InvalidCounts {
                vertex_count,
                index_count,
            } => write!(
                f,
                "invalid glcar mesh counts: vertices={vertex_count}, indices={index_count}"
            ),
            Self::InvalidVertexAttribute {
                vertex_index,
                field,
                value,
            } => write!(
                f,
                "invalid glcar vertex {vertex_index} field '{field}' value {value}"
            ),
            Self::IndexOutOfBounds {
                index_offset,
                index_value,
                vertex_count,
            } => write!(
                f,
                "glcar index[{index_offset}] = {index_value} out of bounds for {vertex_count} vertices"
            ),
        }
    }
}

impl std::error::Error for GlCarError {}

/// Parsed `GLCAR1` 304-byte metadata header.
#[derive(Debug, Clone, PartialEq)]
pub struct GlCarHeader {
    pub id: String,
    pub display_name: String,
    pub scale_fit: f32,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub wheel_centers: [[f32; 3]; 4],
    pub engine_bay_anchor: [f32; 3],
    pub lamp_bloom_anchors: [[f32; 3]; 7],
    pub lamp_bloom_valid_mask: u32,
    pub ieloop_overlay_fit: [f32; 2],
    pub vertex_count: u32,
    pub index_count: u32,
}

impl GlCarHeader {
    /// Return the 3D anchor coordinate for lamp slot `0..=6` if valid in `lamp_bloom_valid_mask`.
    pub fn lamp_anchor(&self, slot: usize) -> Option<[f32; 3]> {
        if slot < 7 && (self.lamp_bloom_valid_mask & (1u32 << slot)) != 0 {
            Some(self.lamp_bloom_anchors[slot])
        } else {
            None
        }
    }

    /// Number of triangles in the mesh (`index_count / 3`).
    pub fn tri_count(&self) -> usize {
        (self.index_count as usize) / 3
    }
}

/// Dequantized runtime vertex ready for GLES2 VBO upload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlCarVertex {
    pub pos: [f32; 3],
    pub norm: [f32; 3],
    pub mat_id: u8,
    pub wheel_id: u8,
    pub flags: u16,
}

/// Validated, dequantized 3D vehicle mesh loaded from a `.glcar` pack.
#[derive(Debug, Clone, PartialEq)]
pub struct GlCarMesh {
    pub header: GlCarHeader,
    pub vertices: Vec<GlCarVertex>,
    pub indices: Vec<u16>,
}

impl GlCarMesh {
    /// Number of triangles (`indices.len() / 3`).
    pub fn tri_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Pack vertices into an interleaved `f32` VBO stream (`8 floats / 32 bytes` per vertex):
    /// `[x, y, z, nx, ny, nz, mat_id as f32, wheel_or_edge]`.
    ///
    /// For `MAT_FEATURE_LINE` vertices (`wheel_id == 0`), packs the cross-section AA edge coordinate
    /// (`-0.5` for `EDGE_NEG`, `+0.5` for `EDGE_POS`, `0.0` for legacy untagged ribbons) into the
    /// 8th float so `a_wheel > 0.5` remains strictly false in both vertex shaders while enabling
    /// zero-stride-cost parabolic edge anti-aliasing in fragment shaders.
    pub fn unpack_interleaved_vbo(&self) -> Vec<f32> {
        let mut vbo = Vec::with_capacity(self.vertices.len() * 8);
        for v in &self.vertices {
            let wheel_or_edge = if v.mat_id == MAT_FEATURE_LINE {
                if (v.flags & VERT_FLAG_FEATURE_EDGE_NEG) != 0 {
                    -0.5
                } else if (v.flags & VERT_FLAG_FEATURE_EDGE_POS) != 0 {
                    0.5
                } else {
                    0.0
                }
            } else {
                f32::from(v.wheel_id)
            };
            vbo.extend_from_slice(&[
                v.pos[0],
                v.pos[1],
                v.pos[2],
                v.norm[0],
                v.norm[1],
                v.norm[2],
                f32::from(v.mat_id),
                wheel_or_edge,
            ]);
        }
        vbo
    }
}

/// Catalog entry for a selectable bundled or user-dropped `.glcar` vehicle pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlCarPackEntry {
    pub id: String,
    pub display_name: String,
    /// `None` for the bundled default pack; `Some(path)` for a user `.glcar` file on disk.
    pub path: Option<PathBuf>,
}
