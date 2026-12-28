// SPDX-License-Identifier: GPL-3.0-or-later
//! Brushed-silver Mazda OEM Return Icon provider, bounded file loader, and strict PNG validator.

use super::ContinuityCommand;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read;
use std::path::Path;

/// Hard upper bound on a CarPlay OEM return icon PNG file (`512 KiB`).
pub const MAX_OEM_ICON_BYTES: usize = 512 * 1024;

/// Required Apple CarPlay OEM return icon dimensions (px).
pub const OEM_ICON_SIZES_PX: [u16; 3] = [120, 180, 256];

/// Combined byte ceiling across all 3 OEM return icons (`120` + `180` + `256` px) so
/// `cprxd`'s CarPlay `GET /info` response fits in a single IPv6 `fe80::` TCP IW10 burst:
/// `14,280 B` (10 × 1,428 B MSS w/ TCP timestamps) − `5,235 B` bplist − `160 B` RTSP
/// headers − `252 B` HAP ChaCha20-Poly1305 framing = `8,633 B`.
pub const MAX_OEM_ICON_TOTAL_IW10_BYTES: usize = 8_633;

/// Standard asset filenames inside `crates/greenlight-kodo/assets/`.
pub const OEM_ICON_FILENAMES: [(u16, &str); 3] = [
    (120, "carplay-mazda-oem-120.png"),
    (180, "carplay-mazda-oem-180.png"),
    (256, "carplay-mazda-oem-256.png"),
];

pub const DEFAULT_OEM_ICON_LABEL: &str = "Mazda";

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Validated metadata extracted from a PNG's `IHDR` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PngInfo {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color_type: u8,
    pub interlace: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OemIconError {
    TooShort(usize),
    FileTooLarge {
        max: usize,
        actual: usize,
    },
    NotRegularFile(String),
    InvalidSignature,
    MissingIhdr,
    InvalidIhdrLength(u32),
    InvalidIhdrField(&'static str),
    InvalidIhdrCrc {
        expected: u32,
        actual: u32,
    },
    InvalidChunkCrc {
        chunk: [u8; 4],
        expected: u32,
        actual: u32,
    },
    MissingPlte,
    DuplicatePlte,
    PlteAfterIdat,
    InvalidPlteLength(u32),
    UnexpectedPlte {
        color_type: u8,
    },
    MissingIdat,
    MissingIend,
    InvalidIendLength(u32),
    TrailingBytes(usize),
    UnsupportedColorFormat {
        color_type: u8,
        bit_depth: u8,
        interlace: u8,
    },
    NonSquare {
        width: u32,
        height: u32,
    },
    UnsupportedSize(u32),
    DimensionMismatch {
        expected: u16,
        actual: u32,
    },
    Io(String),
}

impl fmt::Display for OemIconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort(n) => write!(f, "PNG too short ({n} bytes)"),
            Self::FileTooLarge { max, actual } => {
                write!(f, "PNG exceeds maximum size ({actual} bytes > max {max})")
            }
            Self::NotRegularFile(p) => write!(f, "OEM icon path is not a regular file: {p}"),
            Self::InvalidSignature => f.write_str("invalid 8-byte PNG signature"),
            Self::MissingIhdr => f.write_str("first PNG chunk is not IHDR"),
            Self::InvalidIhdrLength(n) => write!(f, "invalid IHDR length {n} (expected 13)"),
            Self::InvalidIhdrField(field) => write!(f, "invalid PNG IHDR field: {field}"),
            Self::InvalidIhdrCrc { expected, actual } => {
                write!(
                    f,
                    "IHDR CRC-32 mismatch: expected {expected:#010x}, got {actual:#010x}"
                )
            }
            Self::InvalidChunkCrc {
                chunk,
                expected,
                actual,
            } => write!(
                f,
                "PNG chunk {:?} CRC-32 mismatch: expected {expected:#010x}, got {actual:#010x}",
                String::from_utf8_lossy(chunk)
            ),
            Self::MissingPlte => {
                f.write_str("indexed PNG (color_type=3) missing required PLTE palette chunk")
            }
            Self::DuplicatePlte => f.write_str("PNG contains duplicate PLTE palette chunk"),
            Self::PlteAfterIdat => f.write_str("PNG PLTE palette chunk appears after IDAT"),
            Self::InvalidPlteLength(n) => {
                write!(
                    f,
                    "invalid PNG PLTE chunk length {n} (expected 3..=768 bytes, multiple of 3)"
                )
            }
            Self::UnexpectedPlte { color_type } => {
                write!(
                    f,
                    "PNG PLTE palette chunk is forbidden for grayscale color_type={color_type}"
                )
            }
            Self::MissingIdat => f.write_str("PNG contains no non-empty IDAT pixel data chunk"),
            Self::MissingIend => f.write_str("PNG missing terminating IEND chunk"),
            Self::InvalidIendLength(n) => write!(f, "invalid IEND chunk length {n} (expected 0)"),
            Self::TrailingBytes(n) => write!(f, "PNG has {n} unexpected trailing bytes after IEND"),
            Self::UnsupportedColorFormat {
                color_type,
                bit_depth,
                interlace,
            } => write!(
                f,
                "unsupported CarPlay OEM icon PNG format (color_type={color_type}, bit_depth={bit_depth}, interlace={interlace}; expected 8-bit non-interlaced RGB/indexed/RGBA)"
            ),
            Self::NonSquare { width, height } => {
                write!(f, "CarPlay OEM icon must be square, got {width}x{height}")
            }
            Self::UnsupportedSize(px) => {
                write!(
                    f,
                    "unsupported CarPlay OEM icon size {px}px (expected 120, 180, or 256)"
                )
            }
            Self::DimensionMismatch { expected, actual } => {
                write!(
                    f,
                    "OEM icon dimension mismatch: expected {expected}px, got {actual}px"
                )
            }
            Self::Io(msg) => write!(f, "OEM icon I/O error: {msg}"),
        }
    }
}

impl std::error::Error for OemIconError {}

/// Standard IEEE 802.3 CRC-32 used by PNG chunks (`IHDR`, `IDAT`, `IEND`).
pub fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn is_valid_png_color_depth(color_type: u8, bit_depth: u8) -> bool {
    match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    }
}

fn parse_png_ihdr(bytes: &[u8]) -> Result<PngInfo, OemIconError> {
    if bytes.len() > MAX_OEM_ICON_BYTES {
        return Err(OemIconError::FileTooLarge {
            max: MAX_OEM_ICON_BYTES,
            actual: bytes.len(),
        });
    }
    if bytes.len() < 45 {
        return Err(OemIconError::TooShort(bytes.len()));
    }
    if bytes[0..8] != PNG_SIGNATURE {
        return Err(OemIconError::InvalidSignature);
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 {
        return Err(OemIconError::InvalidIhdrLength(ihdr_len));
    }
    if &bytes[12..16] != b"IHDR" {
        return Err(OemIconError::MissingIhdr);
    }
    let expected_crc = png_crc32(&bytes[12..29]);
    let actual_crc = u32::from_be_bytes([bytes[29], bytes[30], bytes[31], bytes[32]]);
    if expected_crc != actual_crc {
        return Err(OemIconError::InvalidIhdrCrc {
            expected: expected_crc,
            actual: actual_crc,
        });
    }

    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let bit_depth = bytes[24];
    let color_type = bytes[25];
    let compression = bytes[26];
    let filter = bytes[27];
    let interlace = bytes[28];

    if width == 0 || height == 0 {
        return Err(OemIconError::InvalidIhdrField("zero width or height"));
    }
    if !is_valid_png_color_depth(color_type, bit_depth) {
        return Err(OemIconError::InvalidIhdrField(
            "invalid (color_type, bit_depth) pair",
        ));
    }
    if compression != 0 {
        return Err(OemIconError::InvalidIhdrField("compression must be 0"));
    }
    if filter != 0 {
        return Err(OemIconError::InvalidIhdrField("filter must be 0"));
    }
    if interlace > 1 {
        return Err(OemIconError::InvalidIhdrField("interlace must be 0 or 1"));
    }
    Ok(PngInfo {
        width,
        height,
        bit_depth,
        color_type,
        interlace,
    })
}

/// Validates PNG signature, `IHDR` fields & CRC-32, every chunk's CRC-32, strict `PLTE`
/// palette rules (`3..=768` bytes, multiple of 3, bounded by `2^bit_depth` for indexed PNGs,
/// unique, and strictly before the first `IDAT`), presence of at least one non-empty `IDAT`
/// chunk, zero-length `IEND` terminator, and absence of trailing garbage.
pub fn validate_png_header(bytes: &[u8]) -> Result<PngInfo, OemIconError> {
    let info = parse_png_ihdr(bytes)?;

    // Walk every chunk after IHDR: verify every chunk CRC-32, enforce strict PLTE rules,
    // require >= 1 non-empty IDAT, require zero-length IEND, and reject trailing garbage.
    let mut off = 33usize; // 8 (sig) + 25 (IHDR)
    let mut saw_plte = false;
    let mut saw_any_idat = false;
    let mut saw_non_empty_idat = false;
    let mut saw_iend = false;
    while off + 12 <= bytes.len() {
        let clen_u32 =
            u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let clen = clen_u32 as usize;
        let ctype: [u8; 4] = [
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ];
        let crc_start = off
            .checked_add(8)
            .and_then(|v| v.checked_add(clen))
            .ok_or(OemIconError::MissingIend)?;
        let next = crc_start.checked_add(4).ok_or(OemIconError::MissingIend)?;
        if next > bytes.len() {
            return Err(OemIconError::MissingIend);
        }

        let calc_crc = png_crc32(&bytes[off + 4..crc_start]);
        let stored_crc = u32::from_be_bytes([
            bytes[crc_start],
            bytes[crc_start + 1],
            bytes[crc_start + 2],
            bytes[crc_start + 3],
        ]);
        if calc_crc != stored_crc {
            return Err(OemIconError::InvalidChunkCrc {
                chunk: ctype,
                expected: calc_crc,
                actual: stored_crc,
            });
        }

        if &ctype == b"PLTE" {
            if saw_plte {
                return Err(OemIconError::DuplicatePlte);
            }
            if saw_any_idat {
                return Err(OemIconError::PlteAfterIdat);
            }
            if matches!(info.color_type, 0 | 4) {
                return Err(OemIconError::UnexpectedPlte {
                    color_type: info.color_type,
                });
            }
            let max_plte_bytes = if info.color_type == 3 {
                3u32 << info.bit_depth
            } else {
                768
            };
            if clen_u32 == 0 || clen_u32 > max_plte_bytes || !clen_u32.is_multiple_of(3) {
                return Err(OemIconError::InvalidPlteLength(clen_u32));
            }
            saw_plte = true;
        }
        if &ctype == b"IDAT" {
            saw_any_idat = true;
            if clen > 0 {
                saw_non_empty_idat = true;
            }
        }
        if &ctype == b"IEND" {
            if clen_u32 != 0 {
                return Err(OemIconError::InvalidIendLength(clen_u32));
            }
            if next != bytes.len() {
                return Err(OemIconError::TrailingBytes(bytes.len() - next));
            }
            saw_iend = true;
            break;
        }
        off = next;
    }

    if !saw_iend {
        return Err(OemIconError::MissingIend);
    }
    if info.color_type == 3 && !saw_plte {
        return Err(OemIconError::MissingPlte);
    }
    if !saw_non_empty_idat {
        return Err(OemIconError::MissingIdat);
    }

    Ok(info)
}

/// Lightweight IPC descriptor for one OEM icon size (`120`, `180`, or `256` px).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OemIconDescriptor {
    pub width_px: u16,
    pub height_px: u16,
    pub prerendered: bool,
    pub byte_len: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Validated in-memory CarPlay OEM return icon PNG (`120`, `180`, or `256` px).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OemIconAsset {
    pub width_px: u16,
    pub height_px: u16,
    pub prerendered: bool,
    pub path: Option<String>,
    pub png_bytes: Vec<u8>,
}

impl OemIconAsset {
    /// Validates `png_bytes` as a bounded, square 120/180/256px 8-bit non-interlaced
    /// RGB (`color_type=2`), indexed-palette (`color_type=3` with valid `PLTE`), or RGBA
    /// (`color_type=6`) CarPlay OEM icon PNG.
    pub fn from_png_bytes(
        png_bytes: Vec<u8>,
        expected_size_px: Option<u16>,
        prerendered: bool,
        path: Option<String>,
    ) -> Result<Self, OemIconError> {
        if png_bytes.len() > MAX_OEM_ICON_BYTES {
            return Err(OemIconError::FileTooLarge {
                max: MAX_OEM_ICON_BYTES,
                actual: png_bytes.len(),
            });
        }
        let info = validate_png_header(&png_bytes)?;
        if !matches!(info.color_type, 2 | 3 | 6) || info.bit_depth != 8 || info.interlace != 0 {
            return Err(OemIconError::UnsupportedColorFormat {
                color_type: info.color_type,
                bit_depth: info.bit_depth,
                interlace: info.interlace,
            });
        }
        if info.width != info.height {
            return Err(OemIconError::NonSquare {
                width: info.width,
                height: info.height,
            });
        }
        if !OEM_ICON_SIZES_PX
            .iter()
            .any(|&s| u32::from(s) == info.width)
        {
            return Err(OemIconError::UnsupportedSize(info.width));
        }
        if let Some(exp) = expected_size_px
            && u32::from(exp) != info.width
        {
            return Err(OemIconError::DimensionMismatch {
                expected: exp,
                actual: info.width,
            });
        }
        let px = info.width as u16;
        Ok(Self {
            width_px: px,
            height_px: px,
            prerendered,
            path,
            png_bytes,
        })
    }

    pub fn descriptor(&self) -> OemIconDescriptor {
        OemIconDescriptor {
            width_px: self.width_px,
            height_px: self.height_px,
            prerendered: self.prerendered,
            byte_len: self.png_bytes.len(),
            path: self.path.clone(),
        }
    }
}

/// Complete set of 3 brushed-silver Mazda OEM return icons (`120`, `180`, `256` px).
#[derive(Debug, Clone)]
pub struct OemIconSet {
    pub label: String,
    pub icons: [OemIconAsset; 3],
}

fn read_regular_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, OemIconError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| OemIconError::Io(format!("{}: {e}", path.display())))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(OemIconError::NotRegularFile(path.display().to_string()));
    }
    if meta.len() > max_bytes as u64 {
        return Err(OemIconError::FileTooLarge {
            max: max_bytes,
            actual: usize::try_from(meta.len()).unwrap_or(usize::MAX),
        });
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| OemIconError::Io(format!("{}: {e}", path.display())))?;
    let fmeta = file
        .metadata()
        .map_err(|e| OemIconError::Io(format!("{}: {e}", path.display())))?;
    if !fmeta.is_file() {
        return Err(OemIconError::NotRegularFile(path.display().to_string()));
    }
    if fmeta.len() > max_bytes as u64 {
        return Err(OemIconError::FileTooLarge {
            max: max_bytes,
            actual: usize::try_from(fmeta.len()).unwrap_or(usize::MAX),
        });
    }
    let mut bytes = Vec::with_capacity((fmeta.len() as usize).min(max_bytes));
    file.take((max_bytes as u64) + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| OemIconError::Io(format!("{}: {e}", path.display())))?;
    if bytes.len() > max_bytes {
        return Err(OemIconError::FileTooLarge {
            max: max_bytes,
            actual: bytes.len(),
        });
    }
    Ok(bytes)
}

impl OemIconSet {
    /// Loads and validates `carplay-mazda-oem-{120,180,256}.png` from `assets_dir`
    /// with regular-file and `MAX_OEM_ICON_BYTES` (`512 KiB`) bounds checks.
    pub fn load_from_dir(assets_dir: &Path) -> Result<Self, OemIconError> {
        let mut loaded = Vec::with_capacity(3);
        for (size_px, fname) in OEM_ICON_FILENAMES {
            let p = assets_dir.join(fname);
            let bytes = read_regular_file_bounded(&p, MAX_OEM_ICON_BYTES)?;
            let asset = OemIconAsset::from_png_bytes(
                bytes,
                Some(size_px),
                true,
                Some(p.to_string_lossy().into_owned()),
            )?;
            loaded.push(asset);
        }
        let [i120, i180, i256]: [OemIconAsset; 3] = loaded
            .try_into()
            .map_err(|_| OemIconError::Io("expected 3 OEM icon assets".into()))?;
        Ok(Self {
            label: DEFAULT_OEM_ICON_LABEL.to_string(),
            icons: [i120, i180, i256],
        })
    }

    /// Builds an [`OemIconSet`] from validated in-memory PNG byte vectors (`120`, `180`, `256` px).
    pub fn from_png_triple(
        png_120: Vec<u8>,
        png_180: Vec<u8>,
        png_256: Vec<u8>,
    ) -> Result<Self, OemIconError> {
        let i120 = OemIconAsset::from_png_bytes(png_120, Some(120), true, None)?;
        let i180 = OemIconAsset::from_png_bytes(png_180, Some(180), true, None)?;
        let i256 = OemIconAsset::from_png_bytes(png_256, Some(256), true, None)?;
        Ok(Self {
            label: DEFAULT_OEM_ICON_LABEL.to_string(),
            icons: [i120, i180, i256],
        })
    }

    pub fn get(&self, size_px: u16) -> Option<&OemIconAsset> {
        self.icons.iter().find(|i| i.width_px == size_px)
    }

    pub fn descriptors(&self) -> Vec<OemIconDescriptor> {
        self.icons.iter().map(OemIconAsset::descriptor).collect()
    }

    pub fn to_set_oem_icons_command(&self) -> ContinuityCommand {
        ContinuityCommand::SetOemIcons {
            label: self.label.clone(),
            icons: self.descriptors(),
        }
    }
}
