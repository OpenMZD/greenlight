//! Per-tile binary payload encoder and strict validating decoder for `.glmap` v1.

use super::types::{
    FeatureLayer, GeometryKind, MAX_FEATURES_PER_TILE, MAX_LABEL_BYTES, MAX_TILE_PAYLOAD_BYTES,
    MAX_TOTAL_VERTICES_PER_TILE, MAX_VERTICES_PER_FEATURE, MapError, VectorFeature, VectorTile,
    sanitize_label,
};
use crate::geo::{TILE_EXTENT, TileId};

/// Encode a single [`VectorTile`] into its compact binary payload.
pub fn encode_tile_payload(tile: &VectorTile) -> Result<Vec<u8>, MapError> {
    if tile.features.len() > MAX_FEATURES_PER_TILE {
        return Err(MapError::LimitExceeded("MAX_FEATURES_PER_TILE"));
    }
    let mut out = Vec::new();
    out.extend_from_slice(&(tile.features.len() as u16).to_le_bytes());

    let mut total_verts = 0usize;
    for feat in &tile.features {
        let min_verts = match feat.kind {
            GeometryKind::Point => 1,
            GeometryKind::Polyline => 2,
            GeometryKind::Polygon => 3,
        };
        if feat.vertices.len() < min_verts {
            return Err(MapError::InvalidFeature("insufficient vertices"));
        }
        if feat.vertices.len() > MAX_VERTICES_PER_FEATURE {
            return Err(MapError::LimitExceeded("MAX_VERTICES_PER_FEATURE"));
        }
        total_verts = total_verts.saturating_add(feat.vertices.len());
        if total_verts > MAX_TOTAL_VERTICES_PER_TILE {
            return Err(MapError::LimitExceeded("MAX_TOTAL_VERTICES_PER_TILE"));
        }

        let clean_label = feat.label.as_deref().and_then(sanitize_label);
        let label_bytes: &[u8] = clean_label.as_deref().map_or(&[], str::as_bytes);

        // Recompute tight AABB on encode so malformed caller structs cannot emit stale bounds.
        let mut min_x = u16::MAX;
        let mut min_y = u16::MAX;
        let mut max_x = 0u16;
        let mut max_y = 0u16;
        for &(x, y) in &feat.vertices {
            if x > TILE_EXTENT || y > TILE_EXTENT {
                return Err(MapError::InvalidFeature("vertex exceeds TILE_EXTENT"));
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }

        out.push(feat.layer as u8);
        out.push(feat.kind as u8);
        out.push(feat.min_zoom);
        out.push(feat.width_hint_px);
        out.extend_from_slice(&min_x.to_le_bytes());
        out.extend_from_slice(&min_y.to_le_bytes());
        out.extend_from_slice(&max_x.to_le_bytes());
        out.extend_from_slice(&max_y.to_le_bytes());
        out.extend_from_slice(&(feat.vertices.len() as u16).to_le_bytes());
        out.push(label_bytes.len() as u8);
        out.push(0u8); // reserved

        for &(x, y) in &feat.vertices {
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        out.extend_from_slice(label_bytes);
    }

    if out.len() > MAX_TILE_PAYLOAD_BYTES {
        return Err(MapError::LimitExceeded("MAX_TILE_PAYLOAD_BYTES"));
    }
    Ok(out)
}

/// Decode and validate a single [`VectorTile`] from a CRC32-verified binary payload.
pub fn decode_tile_payload(id: TileId, bytes: &[u8]) -> Result<VectorTile, MapError> {
    if bytes.len() > MAX_TILE_PAYLOAD_BYTES {
        return Err(MapError::LimitExceeded("MAX_TILE_PAYLOAD_BYTES"));
    }
    if bytes.len() < 2 {
        return Err(MapError::Truncated);
    }
    let feature_count = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    if feature_count > MAX_FEATURES_PER_TILE {
        return Err(MapError::LimitExceeded("MAX_FEATURES_PER_TILE"));
    }

    let mut pos = 2usize;
    let mut features = Vec::with_capacity(feature_count.min(bytes.len() / 16));
    let mut total_verts = 0usize;

    for _ in 0..feature_count {
        if pos + 16 > bytes.len() {
            return Err(MapError::Truncated);
        }
        let layer = FeatureLayer::from_u8(bytes[pos])
            .ok_or(MapError::InvalidFeature("unknown feature layer"))?;
        let kind = GeometryKind::from_u8(bytes[pos + 1])
            .ok_or(MapError::InvalidFeature("unknown geometry kind"))?;
        let min_zoom = bytes[pos + 2];
        let width_hint_px = bytes[pos + 3];
        let bbox_min_x = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]);
        let bbox_min_y = u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]);
        let bbox_max_x = u16::from_le_bytes([bytes[pos + 8], bytes[pos + 9]]);
        let bbox_max_y = u16::from_le_bytes([bytes[pos + 10], bytes[pos + 11]]);
        let vertex_count = usize::from(u16::from_le_bytes([bytes[pos + 12], bytes[pos + 13]]));
        let label_len = usize::from(bytes[pos + 14]);
        let reserved = bytes[pos + 15];
        pos += 16;

        if reserved != 0 {
            return Err(MapError::NonZeroReserved);
        }
        let min_verts = match kind {
            GeometryKind::Point => 1,
            GeometryKind::Polyline => 2,
            GeometryKind::Polygon => 3,
        };
        if vertex_count < min_verts {
            return Err(MapError::InvalidFeature("insufficient vertices for kind"));
        }
        if vertex_count > MAX_VERTICES_PER_FEATURE {
            return Err(MapError::LimitExceeded("MAX_VERTICES_PER_FEATURE"));
        }
        if label_len > MAX_LABEL_BYTES {
            return Err(MapError::LimitExceeded("MAX_LABEL_BYTES"));
        }
        total_verts = total_verts.saturating_add(vertex_count);
        if total_verts > MAX_TOTAL_VERTICES_PER_TILE {
            return Err(MapError::LimitExceeded("MAX_TOTAL_VERTICES_PER_TILE"));
        }

        let vert_bytes = vertex_count
            .checked_mul(4)
            .ok_or(MapError::LimitExceeded("vertex bytes overflow"))?;
        let end = pos
            .checked_add(vert_bytes)
            .and_then(|v| v.checked_add(label_len))
            .ok_or(MapError::Truncated)?;
        if end > bytes.len() {
            return Err(MapError::Truncated);
        }

        let mut vertices = Vec::with_capacity(vertex_count);
        let mut calc_min_x = u16::MAX;
        let mut calc_min_y = u16::MAX;
        let mut calc_max_x = 0u16;
        let mut calc_max_y = 0u16;
        for _ in 0..vertex_count {
            let x = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            let y = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            pos += 4;
            if x > TILE_EXTENT || y > TILE_EXTENT {
                return Err(MapError::InvalidFeature("vertex exceeds TILE_EXTENT"));
            }
            calc_min_x = calc_min_x.min(x);
            calc_min_y = calc_min_y.min(y);
            calc_max_x = calc_max_x.max(x);
            calc_max_y = calc_max_y.max(y);
            vertices.push((x, y));
        }

        // Verify stored AABB is consistent with decoded vertices (prevents culling spoof).
        if bbox_min_x > calc_min_x
            || bbox_min_y > calc_min_y
            || bbox_max_x < calc_max_x
            || bbox_max_y < calc_max_y
            || bbox_max_x > TILE_EXTENT
            || bbox_max_y > TILE_EXTENT
        {
            return Err(MapError::InvalidFeature(
                "inconsistent feature bounding box",
            ));
        }

        let label = if label_len > 0 {
            let raw = std::str::from_utf8(&bytes[pos..pos + label_len])
                .map_err(|_| MapError::InvalidUtf8)?;
            pos += label_len;
            sanitize_label(raw)
        } else {
            None
        };

        features.push(VectorFeature {
            layer,
            kind,
            min_zoom,
            width_hint_px,
            bbox_min: (calc_min_x, calc_min_y),
            bbox_max: (calc_max_x, calc_max_y),
            vertices,
            label,
        });
    }

    if pos != bytes.len() {
        return Err(MapError::TrailingBytes(bytes.len() - pos));
    }

    Ok(VectorTile { id, features })
}
