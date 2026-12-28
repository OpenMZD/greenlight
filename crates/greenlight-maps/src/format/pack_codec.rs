//! Whole-pack `.glmap` v1 encoder, CRC32-verified directory indexer, and eager decoder.

use super::tile_codec::{decode_tile_payload, encode_tile_payload};
use super::types::{
    DIR_ENTRY_BYTES, HEADER_FIXED_BYTES, MAP_PACK_FORMAT_VERSION, MAP_PACK_MAGIC, MAX_LABEL_BYTES,
    MAX_PACK_BYTES, MAX_TILE_PAYLOAD_BYTES, MAX_TILES_PER_PACK, MapError, MapPack,
    TileDirectoryEntry, VerifiedPackIndex, crc32_ieee, sanitize_label,
};
use crate::geo::TileId;
use std::collections::{BTreeMap, BTreeSet};

/// Encode a complete [`MapPack`] into a self-contained, doubly CRC32-protected `.glmap` binary.
pub fn encode_pack(pack: &MapPack) -> Result<Vec<u8>, MapError> {
    if pack.tiles.len() > MAX_TILES_PER_PACK {
        return Err(MapError::LimitExceeded("MAX_TILES_PER_PACK"));
    }
    let region_clean = sanitize_label(&pack.region_name).unwrap_or_else(|| "Greenlight".into());
    let region_bytes = region_clean.as_bytes();

    // Encode all tile payloads first so we know exact directory offsets.
    let mut encoded_tiles: Vec<(TileId, Vec<u8>, u32)> = Vec::with_capacity(pack.tiles.len());
    for (&id, tile) in &pack.tiles {
        if TileId::new(id.z, id.x, id.y).is_none() || tile.id != id {
            return Err(MapError::InvalidTileId {
                z: id.z,
                x: id.x,
                y: id.y,
            });
        }
        let payload = encode_tile_payload(tile)?;
        let crc = crc32_ieee(&payload);
        encoded_tiles.push((id, payload, crc));
    }

    let header_len = HEADER_FIXED_BYTES + region_bytes.len();
    let dir_len = encoded_tiles
        .len()
        .checked_mul(DIR_ENTRY_BYTES)
        .ok_or(MapError::LimitExceeded("directory size overflow"))?;
    let payload_start = header_len
        .checked_add(dir_len)
        .ok_or(MapError::LimitExceeded("payload start overflow"))?;

    let mut total_payload = 0usize;
    for (_, p, _) in &encoded_tiles {
        total_payload = total_payload
            .checked_add(p.len())
            .ok_or(MapError::LimitExceeded("total payload overflow"))?;
    }
    let total_size = payload_start
        .checked_add(total_payload)
        .and_then(|n| n.checked_add(4))
        .ok_or(MapError::LimitExceeded("total pack size overflow"))?;
    if total_size > MAX_PACK_BYTES {
        return Err(MapError::PackTooLarge {
            size: total_size,
            max: MAX_PACK_BYTES,
        });
    }

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(&MAP_PACK_MAGIC);
    out.extend_from_slice(&MAP_PACK_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&pack.pack_version.to_le_bytes());
    out.extend_from_slice(&pack.created_epoch_s.to_le_bytes());
    out.extend_from_slice(&(encoded_tiles.len() as u32).to_le_bytes());
    out.extend_from_slice(&(region_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(region_bytes);

    let mut cursor = payload_start;
    for (id, payload, tile_crc) in &encoded_tiles {
        out.push(id.z);
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&id.x.to_le_bytes());
        out.extend_from_slice(&id.y.to_le_bytes());
        out.extend_from_slice(&(cursor as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&tile_crc.to_le_bytes());
        cursor += payload.len();
    }

    for (_, payload, _) in &encoded_tiles {
        out.extend_from_slice(payload);
    }

    let pack_crc = crc32_ieee(&out);
    out.extend_from_slice(&pack_crc.to_le_bytes());
    Ok(out)
}

/// Verify whole-pack CRC32, header invariants, and directory bounds without decoding all tile
/// geometries up front.
pub fn parse_and_verify_pack_index(bytes: &[u8]) -> Result<VerifiedPackIndex, MapError> {
    if bytes.len() > MAX_PACK_BYTES {
        return Err(MapError::PackTooLarge {
            size: bytes.len(),
            max: MAX_PACK_BYTES,
        });
    }
    if bytes.len() < HEADER_FIXED_BYTES + 4 {
        return Err(MapError::Truncated);
    }
    if bytes[0..4] != MAP_PACK_MAGIC {
        return Err(MapError::InvalidMagic);
    }

    // Verify whole-pack CRC32 FIRST before trusting any length or offset field!
    let body_len = bytes.len() - 4;
    let expected_crc = u32::from_le_bytes([
        bytes[body_len],
        bytes[body_len + 1],
        bytes[body_len + 2],
        bytes[body_len + 3],
    ]);
    let actual_crc = crc32_ieee(&bytes[..body_len]);
    if expected_crc != actual_crc {
        return Err(MapError::PackCrcMismatch {
            expected: expected_crc,
            actual: actual_crc,
        });
    }

    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != MAP_PACK_FORMAT_VERSION {
        return Err(MapError::UnsupportedVersion(version));
    }
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    if flags != 0 {
        return Err(MapError::NonZeroReserved);
    }

    let pack_version = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    let created_epoch_s = u64::from_le_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
    ]);
    let tile_count = usize::try_from(u32::from_le_bytes([
        bytes[24], bytes[25], bytes[26], bytes[27],
    ]))
    .map_err(|_| MapError::LimitExceeded("MAX_TILES_PER_PACK"))?;
    if tile_count > MAX_TILES_PER_PACK {
        return Err(MapError::LimitExceeded("MAX_TILES_PER_PACK"));
    }

    let region_len = usize::from(u16::from_le_bytes([bytes[28], bytes[29]]));
    if region_len > MAX_LABEL_BYTES {
        return Err(MapError::LimitExceeded("MAX_LABEL_BYTES"));
    }

    let dir_start = HEADER_FIXED_BYTES
        .checked_add(region_len)
        .ok_or(MapError::Truncated)?;
    let dir_bytes = tile_count
        .checked_mul(DIR_ENTRY_BYTES)
        .ok_or(MapError::LimitExceeded("directory overflow"))?;
    let payload_region_start = dir_start
        .checked_add(dir_bytes)
        .ok_or(MapError::Truncated)?;
    if payload_region_start > body_len {
        return Err(MapError::Truncated);
    }

    let region_raw = std::str::from_utf8(&bytes[HEADER_FIXED_BYTES..dir_start])
        .map_err(|_| MapError::InvalidUtf8)?;
    let region_name = sanitize_label(region_raw).unwrap_or_else(|| "Greenlight".into());

    let mut entries = BTreeMap::new();
    let mut seen_ids = BTreeSet::new();
    let mut expected_offset = payload_region_start;
    let mut pos = dir_start;

    for _ in 0..tile_count {
        let z = bytes[pos];
        if bytes[pos + 1] != 0 || bytes[pos + 2] != 0 || bytes[pos + 3] != 0 {
            return Err(MapError::NonZeroReserved);
        }
        let x = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]);
        let y = u32::from_le_bytes([
            bytes[pos + 8],
            bytes[pos + 9],
            bytes[pos + 10],
            bytes[pos + 11],
        ]);
        let offset = usize::try_from(u32::from_le_bytes([
            bytes[pos + 12],
            bytes[pos + 13],
            bytes[pos + 14],
            bytes[pos + 15],
        ]))
        .map_err(|_| MapError::InvalidTileSlice(TileId { z, x, y }))?;
        let payload_len = usize::try_from(u32::from_le_bytes([
            bytes[pos + 16],
            bytes[pos + 17],
            bytes[pos + 18],
            bytes[pos + 19],
        ]))
        .map_err(|_| MapError::LimitExceeded("MAX_TILE_PAYLOAD_BYTES"))?;
        let tile_crc32 = u32::from_le_bytes([
            bytes[pos + 20],
            bytes[pos + 21],
            bytes[pos + 22],
            bytes[pos + 23],
        ]);
        pos += DIR_ENTRY_BYTES;

        let id = TileId::new(z, x, y).ok_or(MapError::InvalidTileId { z, x, y })?;
        if !seen_ids.insert(id) {
            return Err(MapError::DuplicateTile(id));
        }
        if payload_len > MAX_TILE_PAYLOAD_BYTES {
            return Err(MapError::LimitExceeded("MAX_TILE_PAYLOAD_BYTES"));
        }
        // Require strictly contiguous, non-overlapping payloads covering the exact body.
        let end = offset
            .checked_add(payload_len)
            .ok_or(MapError::InvalidTileSlice(id))?;
        if offset != expected_offset || end > body_len {
            return Err(MapError::InvalidTileSlice(id));
        }
        expected_offset = end;

        entries.insert(
            id,
            TileDirectoryEntry {
                id,
                offset,
                payload_len,
                tile_crc32,
            },
        );
    }

    if expected_offset != body_len {
        return Err(MapError::TrailingBytes(body_len - expected_offset));
    }

    Ok(VerifiedPackIndex {
        region_name,
        pack_version,
        created_epoch_s,
        entries,
    })
}

/// Decode and verify every tile in a `.glmap` pack eagerly.
pub fn decode_pack(bytes: &[u8]) -> Result<MapPack, MapError> {
    let index = parse_and_verify_pack_index(bytes)?;
    let mut tiles = BTreeMap::new();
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
        let tile = decode_tile_payload(id, slice)?;
        tiles.insert(id, tile);
    }
    Ok(MapPack {
        region_name: index.region_name,
        pack_version: index.pack_version,
        created_epoch_s: index.created_epoch_s,
        tiles,
    })
}
