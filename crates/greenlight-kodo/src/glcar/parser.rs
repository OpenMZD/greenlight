// SPDX-License-Identifier: GPL-3.0-or-later
//! Fail-closed `GLCAR1` binary parser, dequantizer, IEEE CRC32 verifier, and safe file discovery.

use super::{
    GLCAR_HEADER_BYTES, GLCAR_MAGIC, GLCAR_MAX_INDICES, GLCAR_MAX_MAT_ID, GLCAR_MAX_VERTICES,
    GLCAR_MAX_WHEEL_ID, GLCAR_VERSION, GlCarError, GlCarHeader, GlCarMesh, GlCarPackEntry,
    GlCarVertex, LAMP_MASK_VALID_BITS, MAX_GLCAR_FILE_BYTES, MAX_USER_GLCAR_PACKS,
    VERT_FLAG_FEATURE_LINE, bundled_default_glcar,
};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Parse and strictly validate a `GLCAR1` binary pack from raw bytes.
pub fn load_glcar_from_bytes(bytes: &[u8]) -> Result<GlCarMesh, GlCarError> {
    if bytes.len() > MAX_GLCAR_FILE_BYTES {
        return Err(GlCarError::FileTooLarge {
            len: bytes.len(),
            max: MAX_GLCAR_FILE_BYTES,
        });
    }
    if bytes.len() < GLCAR_HEADER_BYTES {
        return Err(GlCarError::Truncated {
            actual: bytes.len(),
            expected: GLCAR_HEADER_BYTES,
        });
    }
    if bytes[0..8] != GLCAR_MAGIC {
        return Err(GlCarError::InvalidMagic);
    }
    let version = read_u32_le(bytes, 8);
    if version != GLCAR_VERSION {
        return Err(GlCarError::UnsupportedVersion(version));
    }
    let stored_crc = read_u32_le(bytes, 12);
    let computed_crc = crc32_ieee(&bytes[16..]);
    if stored_crc != computed_crc {
        return Err(GlCarError::CrcMismatch {
            expected: stored_crc,
            actual: computed_crc,
        });
    }

    let header = parse_header(bytes)?;
    let v_count = header.vertex_count as usize;
    let i_count = header.index_count as usize;
    let v_bytes = v_count.checked_mul(16).ok_or(GlCarError::InvalidCounts {
        vertex_count: header.vertex_count,
        index_count: header.index_count,
    })?;
    let i_bytes = i_count.checked_mul(2).ok_or(GlCarError::InvalidCounts {
        vertex_count: header.vertex_count,
        index_count: header.index_count,
    })?;
    let expected_len = GLCAR_HEADER_BYTES
        .checked_add(v_bytes)
        .and_then(|n| n.checked_add(i_bytes))
        .ok_or(GlCarError::InvalidCounts {
            vertex_count: header.vertex_count,
            index_count: header.index_count,
        })?;
    if bytes.len() < expected_len {
        return Err(GlCarError::Truncated {
            actual: bytes.len(),
            expected: expected_len,
        });
    }
    if bytes.len() > expected_len {
        return Err(GlCarError::TrailingBytes {
            actual: bytes.len(),
            expected: expected_len,
        });
    }

    let vertices = decode_vertices(
        &bytes[GLCAR_HEADER_BYTES..GLCAR_HEADER_BYTES + v_bytes],
        &header,
    )?;
    let idx_start = GLCAR_HEADER_BYTES + v_bytes;
    let indices = decode_indices(&bytes[idx_start..idx_start + i_bytes], v_count)?;

    Ok(GlCarMesh {
        header,
        vertices,
        indices,
    })
}

/// Safely load a `.glcar` pack from a regular non-symlink file capped at `MAX_GLCAR_FILE_BYTES`.
///
/// On Unix, opens atomically with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` so symlinks, FIFOs,
/// and special device nodes cannot race or block the compositor before `fstat` validation.
pub fn load_glcar_from_file(path: &Path) -> Result<GlCarMesh, GlCarError> {
    let file = open_regular_no_follow(path)?;
    let fstat = file.metadata().map_err(|e| GlCarError::Io(e.to_string()))?;
    if !fstat.file_type().is_file() {
        return Err(GlCarError::UnsafeFilePath);
    }
    if fstat.len() > MAX_GLCAR_FILE_BYTES as u64 {
        return Err(GlCarError::FileTooLarge {
            len: usize::try_from(fstat.len()).unwrap_or(usize::MAX),
            max: MAX_GLCAR_FILE_BYTES,
        });
    }

    let mut buf = Vec::with_capacity(usize::try_from(fstat.len()).unwrap_or(0));
    file.take(MAX_GLCAR_FILE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| GlCarError::Io(e.to_string()))?;
    if buf.len() > MAX_GLCAR_FILE_BYTES {
        return Err(GlCarError::FileTooLarge {
            len: buf.len(),
            max: MAX_GLCAR_FILE_BYTES,
        });
    }
    load_glcar_from_bytes(&buf)
}

#[cfg(unix)]
fn open_regular_no_follow(path: &Path) -> Result<File, GlCarError> {
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| {
            if err.raw_os_error() == Some(libc::ELOOP) {
                GlCarError::UnsafeFilePath
            } else {
                GlCarError::Io(err.to_string())
            }
        })
}

#[cfg(not(unix))]
fn open_regular_no_follow(path: &Path) -> Result<File, GlCarError> {
    let lstat = fs::symlink_metadata(path).map_err(|e| GlCarError::Io(e.to_string()))?;
    if lstat.file_type().is_symlink() || !lstat.file_type().is_file() {
        return Err(GlCarError::UnsafeFilePath);
    }
    OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| GlCarError::Io(e.to_string()))
}

/// Scan `dir` for valid user-dropped `*.glcar` packs, skipping symlinks, oversized, or corrupt files.
pub fn discover_user_glcar_packs(dir: &Path) -> Vec<GlCarPackEntry> {
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return Vec::new();
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return Vec::new();
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut candidates: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("glcar"))
        })
        .take(MAX_USER_GLCAR_PACKS * 4)
        .collect();
    candidates.sort();

    let mut seen_ids = BTreeSet::new();
    let mut entries = Vec::new();
    for path in candidates {
        if entries.len() >= MAX_USER_GLCAR_PACKS {
            break;
        }
        let Ok(mesh) = load_glcar_from_file(&path) else {
            continue;
        };
        if seen_ids.insert(mesh.header.id.clone()) {
            entries.push(GlCarPackEntry {
                id: mesh.header.id,
                display_name: mesh.header.display_name,
                path: Some(path),
            });
        }
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
}

/// Return the bundled default vehicle pack followed by any valid user-dropped packs in `user_dir`.
pub fn list_available_glcar_packs(user_dir: Option<&Path>) -> Vec<GlCarPackEntry> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    if let Ok(default_mesh) = bundled_default_glcar() {
        seen.insert(default_mesh.header.id.clone());
        out.push(GlCarPackEntry {
            id: default_mesh.header.id,
            display_name: default_mesh.header.display_name,
            path: None,
        });
    }
    if let Some(dir) = user_dir {
        for entry in discover_user_glcar_packs(dir) {
            if seen.insert(entry.id.clone()) {
                out.push(entry);
            }
        }
    }
    out
}

fn parse_header(bytes: &[u8]) -> Result<GlCarHeader, GlCarError> {
    let id = read_fixed_id(&bytes[16..48])?;
    let display_name = read_fixed_display_name(&bytes[48..112])?;
    let scale_fit = read_finite_f32(bytes, 112, "scale_fit")?;
    if !(0.05..=10.0).contains(&scale_fit) {
        return Err(GlCarError::InvalidHeaderValue("scale_fit"));
    }

    let bbox_min = read_vec3(bytes, 116, "bbox_min")?;
    let bbox_max = read_vec3(bytes, 128, "bbox_max")?;
    for k in 0..3 {
        let span = bbox_max[k] - bbox_min[k];
        if !span.is_finite() || span < 0.0 || span > 20.0 {
            return Err(GlCarError::InvalidHeaderValue("bbox"));
        }
    }

    let mut wheel_centers = [[0.0f32; 3]; 4];
    for (wi, slot) in wheel_centers.iter_mut().enumerate() {
        *slot = read_vec3(bytes, 140 + wi * 12, "wheel_centers")?;
    }
    let engine_bay_anchor = read_vec3(bytes, 188, "engine_bay_anchor")?;

    let mut lamp_bloom_anchors = [[0.0f32; 3]; 7];
    for (li, slot) in lamp_bloom_anchors.iter_mut().enumerate() {
        *slot = read_vec3(bytes, 200 + li * 12, "lamp_bloom_anchors")?;
    }
    let lamp_bloom_valid_mask = read_u32_le(bytes, 284);
    if (lamp_bloom_valid_mask & !LAMP_MASK_VALID_BITS) != 0 {
        return Err(GlCarError::InvalidHeaderValue("lamp_bloom_valid_mask"));
    }

    let ieloop_overlay_fit = [
        read_finite_f32(bytes, 288, "ieloop_overlay_fit")?,
        read_finite_f32(bytes, 292, "ieloop_overlay_fit")?,
    ];
    let vertex_count = read_u32_le(bytes, 296);
    let index_count = read_u32_le(bytes, 300);

    let v_usize = vertex_count as usize;
    let i_usize = index_count as usize;
    if v_usize == 0
        || v_usize > GLCAR_MAX_VERTICES
        || !(3..=GLCAR_MAX_INDICES).contains(&i_usize)
        || !i_usize.is_multiple_of(3)
    {
        return Err(GlCarError::InvalidCounts {
            vertex_count,
            index_count,
        });
    }

    Ok(GlCarHeader {
        id,
        display_name,
        scale_fit,
        bbox_min,
        bbox_max,
        wheel_centers,
        engine_bay_anchor,
        lamp_bloom_anchors,
        lamp_bloom_valid_mask,
        ieloop_overlay_fit,
        vertex_count,
        index_count,
    })
}

fn decode_vertices(raw: &[u8], header: &GlCarHeader) -> Result<Vec<GlCarVertex>, GlCarError> {
    let count = header.vertex_count as usize;
    let span = [
        header.bbox_max[0] - header.bbox_min[0],
        header.bbox_max[1] - header.bbox_min[1],
        header.bbox_max[2] - header.bbox_min[2],
    ];
    let mut out = Vec::with_capacity(count);
    for (vi, chunk) in raw.as_chunks::<16>().0.iter().enumerate() {
        let mat_id = chunk[12];
        if mat_id > GLCAR_MAX_MAT_ID {
            return Err(GlCarError::InvalidVertexAttribute {
                vertex_index: vi,
                field: "mat_id",
                value: u16::from(mat_id),
            });
        }
        let wheel_id = chunk[13];
        if wheel_id > GLCAR_MAX_WHEEL_ID {
            return Err(GlCarError::InvalidVertexAttribute {
                vertex_index: vi,
                field: "wheel_id",
                value: u16::from(wheel_id),
            });
        }
        let flags = u16::from_le_bytes([chunk[14], chunk[15]]);
        if (flags & !VERT_FLAG_FEATURE_LINE) != 0 {
            return Err(GlCarError::InvalidVertexAttribute {
                vertex_index: vi,
                field: "flags",
                value: flags,
            });
        }

        let qpos = [
            i16::from_le_bytes([chunk[0], chunk[1]]),
            i16::from_le_bytes([chunk[2], chunk[3]]),
            i16::from_le_bytes([chunk[4], chunk[5]]),
        ];
        let pos = [
            dequantize_pos(qpos[0], header.bbox_min[0], span[0]),
            dequantize_pos(qpos[1], header.bbox_min[1], span[1]),
            dequantize_pos(qpos[2], header.bbox_min[2], span[2]),
        ];

        let qnrm = [
            i16::from_le_bytes([chunk[6], chunk[7]]),
            i16::from_le_bytes([chunk[8], chunk[9]]),
            i16::from_le_bytes([chunk[10], chunk[11]]),
        ];
        let norm = dequantize_norm(qnrm);

        out.push(GlCarVertex {
            pos,
            norm,
            mat_id,
            wheel_id,
            flags,
        });
    }
    Ok(out)
}

fn decode_indices(raw: &[u8], vertex_count: usize) -> Result<Vec<u16>, GlCarError> {
    let mut out = Vec::with_capacity(raw.len() / 2);
    for (idx_off, chunk) in raw.as_chunks::<2>().0.iter().enumerate() {
        let v = u16::from_le_bytes(*chunk);
        if usize::from(v) >= vertex_count {
            return Err(GlCarError::IndexOutOfBounds {
                index_offset: idx_off,
                index_value: v,
                vertex_count,
            });
        }
        out.push(v);
    }
    Ok(out)
}

fn dequantize_pos(q: i16, min: f32, span: f32) -> f32 {
    let clamped = q.clamp(-32_767, 32_767);
    let u = (f32::from(clamped) + 32_767.0) / 65_534.0;
    min + u * span
}

fn dequantize_norm(q: [i16; 3]) -> [f32; 3] {
    let x = f32::from(q[0].clamp(-32_767, 32_767)) / 32_767.0;
    let y = f32::from(q[1].clamp(-32_767, 32_767)) / 32_767.0;
    let z = f32::from(q[2].clamp(-32_767, 32_767)) / 32_767.0;
    let len = (x * x + y * y + z * z).sqrt();
    if len > 1e-6 {
        [x / len, y / len, z / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn read_fixed_id(slice: &[u8]) -> Result<String, GlCarError> {
    let s = read_null_padded_utf8(slice, "id")?;
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(GlCarError::InvalidHeaderString("id"));
    }
    Ok(s.to_owned())
}

fn read_fixed_display_name(slice: &[u8]) -> Result<String, GlCarError> {
    let s = read_null_padded_utf8(slice, "display_name")?;
    if s.is_empty() || s.chars().any(char::is_control) {
        return Err(GlCarError::InvalidHeaderString("display_name"));
    }
    Ok(s.to_owned())
}

fn read_null_padded_utf8<'a>(slice: &'a [u8], field: &'static str) -> Result<&'a str, GlCarError> {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    if slice[end..].iter().any(|&b| b != 0) {
        return Err(GlCarError::InvalidHeaderString(field));
    }
    std::str::from_utf8(&slice[..end]).map_err(|_| GlCarError::InvalidHeaderString(field))
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn read_finite_f32(bytes: &[u8], off: usize, field: &'static str) -> Result<f32, GlCarError> {
    let v = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    if !v.is_finite() {
        return Err(GlCarError::InvalidHeaderValue(field));
    }
    Ok(v)
}

fn read_vec3(bytes: &[u8], off: usize, field: &'static str) -> Result<[f32; 3], GlCarError> {
    Ok([
        read_finite_f32(bytes, off, field)?,
        read_finite_f32(bytes, off + 4, field)?,
        read_finite_f32(bytes, off + 8, field)?,
    ])
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut b = 0usize;
        while b < 8 {
            c = if (c & 1) != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            b += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

pub(super) fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = CRC32_TABLE[idx] ^ (crc >> 8);
    }
    !crc
}
