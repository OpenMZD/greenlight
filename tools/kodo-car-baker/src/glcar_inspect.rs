// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict runtime-parity validator and inspector for `GLCAR1` binary packs.

use crate::glcar_write::{
    GLCAR_HEADER_BYTES, GLCAR_MAGIC, GLCAR_MAX_MAT_ID, GLCAR_MAX_TRIS, GLCAR_MAX_VERTICES,
    GLCAR_MAX_WHEEL_ID, GLCAR_VERSION, MAX_GLCAR_FILE_BYTES, VERT_FLAG_FEATURE_LINE, crc32_ieee,
};

const LAMP_MASK_VALID_BITS: u32 = 0x7F;
const GLCAR_MAX_INDICES: usize = GLCAR_MAX_TRIS * 3;

#[derive(Debug, Clone)]
pub struct GlCarInspectInfo {
    pub id: String,
    pub display_name: String,
    pub byte_len: usize,
    pub crc32: u32,
    pub scale_fit: f32,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub engine_bay_anchor: [f32; 3],
    pub vertex_count: usize,
    pub index_count: usize,
    pub lamp_bloom_valid_mask: u32,
    pub mat_counts: [usize; 13],
    pub wheel_counts: [usize; 5],
}

pub fn validate_and_inspect_glcar(bytes: &[u8]) -> Result<GlCarInspectInfo, String> {
    if bytes.len() > MAX_GLCAR_FILE_BYTES {
        return Err(format!(
            "file size {} bytes exceeds runtime 512 KiB limit ({MAX_GLCAR_FILE_BYTES})",
            bytes.len()
        ));
    }
    if bytes.len() < GLCAR_HEADER_BYTES {
        return Err("file smaller than 304-byte GLCAR1 header".to_owned());
    }
    if bytes[0..8] != GLCAR_MAGIC {
        return Err("invalid GLCAR1 magic".to_owned());
    }
    let version = read_u32_le(bytes, 8);
    if version != GLCAR_VERSION {
        return Err(format!("unsupported version {version}"));
    }
    let stored_crc = read_u32_le(bytes, 12);
    let calc_crc = crc32_ieee(&bytes[16..]);
    if stored_crc != calc_crc {
        return Err(format!(
            "CRC32 mismatch: header 0x{stored_crc:08x} != computed 0x{calc_crc:08x}"
        ));
    }

    let id = read_null_padded_utf8(&bytes[16..48], "id")?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err("invalid model_id in header".to_owned());
    }
    let display_name = read_null_padded_utf8(&bytes[48..112], "display_name")?;
    if display_name.is_empty() || display_name.chars().any(char::is_control) {
        return Err("invalid display_name in header".to_owned());
    }

    let scale_fit = read_finite_f32(bytes, 112, "scale_fit")?;
    if !(0.05..=10.0).contains(&scale_fit) {
        return Err(format!(
            "scale_fit {scale_fit} out of valid range 0.05..=10.0"
        ));
    }
    let bbox_min = read_vec3_le(bytes, 116, "bbox_min")?;
    let bbox_max = read_vec3_le(bytes, 128, "bbox_max")?;
    for k in 0..3 {
        let span = bbox_max[k] - bbox_min[k];
        if !span.is_finite() || !(0.0..=20.0).contains(&span) {
            return Err(format!("invalid bbox span {span} on axis {k}"));
        }
    }
    for wi in 0..4 {
        let _ = read_vec3_le(bytes, 140 + wi * 12, "wheel_centers")?;
    }
    let engine_bay_anchor = read_vec3_le(bytes, 188, "engine_bay_anchor")?;
    for li in 0..7 {
        let _ = read_vec3_le(bytes, 200 + li * 12, "lamp_bloom_anchors")?;
    }
    let lamp_mask = read_u32_le(bytes, 284);
    if (lamp_mask & !LAMP_MASK_VALID_BITS) != 0 {
        return Err(format!("invalid lamp_bloom_valid_mask 0x{lamp_mask:08x}"));
    }
    let _ = read_finite_f32(bytes, 288, "ieloop_overlay_fit[0]")?;
    let _ = read_finite_f32(bytes, 292, "ieloop_overlay_fit[1]")?;

    let v_count = read_u32_le(bytes, 296) as usize;
    let i_count = read_u32_le(bytes, 300) as usize;
    if v_count == 0
        || v_count > GLCAR_MAX_VERTICES
        || !(3..=GLCAR_MAX_INDICES).contains(&i_count)
        || !i_count.is_multiple_of(3)
    {
        return Err(format!(
            "invalid mesh counts: vertices={v_count}, indices={i_count}"
        ));
    }

    let v_bytes = v_count
        .checked_mul(16)
        .ok_or_else(|| "vertex byte length overflow".to_owned())?;
    let i_bytes = i_count
        .checked_mul(2)
        .ok_or_else(|| "index byte length overflow".to_owned())?;
    let expected_len = GLCAR_HEADER_BYTES
        .checked_add(v_bytes)
        .and_then(|n| n.checked_add(i_bytes))
        .ok_or_else(|| "total byte length overflow".to_owned())?;
    if bytes.len() != expected_len {
        return Err(format!(
            "size mismatch: file {} bytes != expected {expected_len}",
            bytes.len()
        ));
    }

    let mut mat_counts = [0usize; 13];
    let mut wheel_counts = [0usize; 5];
    let v_slice = &bytes[GLCAR_HEADER_BYTES..GLCAR_HEADER_BYTES + v_bytes];
    for (vi, chunk) in v_slice.as_chunks::<16>().0.iter().enumerate() {
        let mat_id = chunk[12];
        if mat_id > GLCAR_MAX_MAT_ID {
            return Err(format!("vertex {vi} has invalid mat_id {mat_id}"));
        }
        let wheel_id = chunk[13];
        if wheel_id > GLCAR_MAX_WHEEL_ID {
            return Err(format!("vertex {vi} has invalid wheel_id {wheel_id}"));
        }
        let flags = u16::from_le_bytes([chunk[14], chunk[15]]);
        if (flags & !VERT_FLAG_FEATURE_LINE) != 0 {
            return Err(format!("vertex {vi} has unsupported flags 0x{flags:04x}"));
        }
        mat_counts[usize::from(mat_id)] += 1;
        wheel_counts[usize::from(wheel_id)] += 1;
    }

    let idx_start = GLCAR_HEADER_BYTES + v_bytes;
    let i_slice = &bytes[idx_start..idx_start + i_bytes];
    for (ioff, chunk) in i_slice.as_chunks::<2>().0.iter().enumerate() {
        let idx = usize::from(u16::from_le_bytes(*chunk));
        if idx >= v_count {
            return Err(format!(
                "index[{ioff}] = {idx} out of bounds for {v_count} vertices"
            ));
        }
    }

    Ok(GlCarInspectInfo {
        id: id.to_owned(),
        display_name: display_name.to_owned(),
        byte_len: bytes.len(),
        crc32: stored_crc,
        scale_fit,
        bbox_min,
        bbox_max,
        engine_bay_anchor,
        vertex_count: v_count,
        index_count: i_count,
        lamp_bloom_valid_mask: lamp_mask,
        mat_counts,
        wheel_counts,
    })
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn read_finite_f32(bytes: &[u8], off: usize, field: &str) -> Result<f32, String> {
    let val = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    if !val.is_finite() {
        return Err(format!("non-finite float in header field '{field}'"));
    }
    Ok(val)
}

fn read_vec3_le(bytes: &[u8], off: usize, field: &str) -> Result<[f32; 3], String> {
    Ok([
        read_finite_f32(bytes, off, field)?,
        read_finite_f32(bytes, off + 4, field)?,
        read_finite_f32(bytes, off + 8, field)?,
    ])
}

fn read_null_padded_utf8<'a>(slice: &'a [u8], field: &str) -> Result<&'a str, String> {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    if slice[end..].iter().any(|&b| b != 0) {
        return Err(format!(
            "non-zero trailing padding in header field '{field}'"
        ));
    }
    std::str::from_utf8(&slice[..end]).map_err(|_| format!("invalid UTF-8 in '{field}'"))
}
