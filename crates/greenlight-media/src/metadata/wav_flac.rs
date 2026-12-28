//! WAV (RIFF/WAVE + `LIST/INFO`) and FLAC (`STREAMINFO` + `VORBIS_COMMENT`) metadata parsers.

use super::{
    MAX_SINGLE_TAG_FRAME_BYTES, MAX_TAG_READ_BYTES, ParsedFields, decode_latin1_or_utf8,
    parse_track_number, parse_year, read_exact_bounded, sanitize_tag_string,
};
use std::io::{self, Read, Seek, SeekFrom};

/// Maximum RIFF chunks inspected in a WAV file (guards against corrupt chunk loops).
const MAX_RIFF_CHUNKS: usize = 128;
/// Maximum FLAC metadata blocks inspected before stopping.
const MAX_FLAC_BLOCKS: usize = 64;
/// Maximum Vorbis comments parsed inside a FLAC `VORBIS_COMMENT` block.
const MAX_VORBIS_COMMENTS: usize = 256;

pub(super) fn parse_wav<R: Read + Seek>(r: &mut R, file_len: u64) -> io::Result<ParsedFields> {
    let mut fields = ParsedFields::default();
    let mut budget = MAX_TAG_READ_BYTES;

    let mut riff_hdr = [0u8; 12];
    if !read_exact_bounded(r, &mut riff_hdr, &mut budget)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated WAV header",
        ));
    }
    if &riff_hdr[0..4] != b"RIFF" || &riff_hdr[8..12] != b"WAVE" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a RIFF/WAVE file",
        ));
    }

    let mut byte_rate = 0u32;
    let mut data_bytes = 0u64;
    let mut pos = 12u64;

    for _ in 0..MAX_RIFF_CHUNKS {
        if pos.checked_add(8).is_none_or(|e| e > file_len) {
            break;
        }
        r.seek(SeekFrom::Start(pos))?;
        let mut chdr = [0u8; 8];
        if !read_exact_bounded(r, &mut chdr, &mut budget)? {
            break;
        }
        let cid = &chdr[0..4];
        let clen = u64::from(u32::from_le_bytes([chdr[4], chdr[5], chdr[6], chdr[7]]));
        let payload_start = pos + 8;
        let available = file_len.saturating_sub(payload_start);
        let bounded_len = clen.min(available);

        match cid {
            b"fmt " if bounded_len >= 16 => {
                let mut fmt_buf = [0u8; 16];
                if read_exact_bounded(r, &mut fmt_buf, &mut budget)? {
                    let ch = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                    let sr = u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                    byte_rate =
                        u32::from_le_bytes([fmt_buf[8], fmt_buf[9], fmt_buf[10], fmt_buf[11]]);
                    let bps = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);
                    fields.channels = ch.min(8) as u8;
                    fields.sample_rate_hz = sr;
                    fields.bits_per_sample = bps.min(64) as u8;
                }
            }
            b"data" => {
                data_bytes = bounded_len;
            }
            b"LIST" if (4..=64 * 1024).contains(&bounded_len) => {
                let list_len = bounded_len as usize;
                if list_len <= budget {
                    let mut list_buf = vec![0u8; list_len];
                    if read_exact_bounded(r, &mut list_buf, &mut budget)?
                        && &list_buf[0..4] == b"INFO"
                    {
                        parse_wav_info_subchunks(&list_buf[4..], &mut fields);
                    }
                }
            }
            _ => {}
        }

        let padded = clen.saturating_add(clen & 1);
        let Some(next_pos) = payload_start.checked_add(padded) else {
            break;
        };
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    if byte_rate > 0 && data_bytes > 0 {
        fields.duration_ms = ((u128::from(data_bytes) * 1000) / u128::from(byte_rate))
            .min(u128::from(u64::MAX)) as u64;
        fields.bitrate_kbps =
            Some(((u64::from(byte_rate) * 8) / 1000).min(u64::from(u32::MAX)) as u32);
    }

    Ok(fields)
}

fn parse_wav_info_subchunks(info: &[u8], fields: &mut ParsedFields) {
    let mut off = 0usize;
    let mut count = 0usize;
    while off.checked_add(8).is_some_and(|e| e <= info.len()) && count < 64 {
        count += 1;
        let id = &info[off..off + 4];
        let len = u32::from_le_bytes([info[off + 4], info[off + 5], info[off + 6], info[off + 7]])
            as usize;
        off += 8;
        let end = off.saturating_add(len).min(info.len());
        let text = decode_latin1_or_utf8(&info[off..end]);
        match id {
            b"INAM" => fields.title = sanitize_tag_string(&text),
            b"IART" => fields.artist = sanitize_tag_string(&text),
            b"IPRD" => fields.album = sanitize_tag_string(&text),
            b"ICRD" => fields.year = parse_year(&text),
            b"ITRK" | b"IPRT" => fields.track_number = parse_track_number(&text),
            _ => {}
        }
        let step = len.saturating_add(len & 1);
        let Some(next) = off.checked_add(step) else {
            break;
        };
        if next > info.len() {
            break;
        }
        off = next;
    }
}

pub(super) fn parse_flac<R: Read + Seek>(r: &mut R, file_len: u64) -> io::Result<ParsedFields> {
    let mut fields = ParsedFields::default();
    let mut budget = MAX_TAG_READ_BYTES;

    let mut magic = [0u8; 4];
    if !read_exact_bounded(r, &mut magic, &mut budget)? || &magic != b"fLaC" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a FLAC stream",
        ));
    }

    let mut pos = 4u64;
    for _ in 0..MAX_FLAC_BLOCKS {
        if pos.checked_add(4).is_none_or(|e| e > file_len) {
            break;
        }
        r.seek(SeekFrom::Start(pos))?;
        let mut bhdr = [0u8; 4];
        if !read_exact_bounded(r, &mut bhdr, &mut budget)? {
            break;
        }
        let is_last = (bhdr[0] & 0x80) != 0;
        let btype = bhdr[0] & 0x7F;
        let blen = u64::from(u32::from_be_bytes([0, bhdr[1], bhdr[2], bhdr[3]]));
        let payload_start = pos + 4;

        match btype {
            0 if blen >= 34 => {
                // STREAMINFO block (exact 34-byte header)
                let mut si = [0u8; 34];
                if read_exact_bounded(r, &mut si, &mut budget)? {
                    let sr = (u32::from(si[10]) << 12)
                        | (u32::from(si[11]) << 4)
                        | (u32::from(si[12]) >> 4);
                    let ch = ((si[12] >> 1) & 0x07) + 1;
                    let bps = (((si[12] & 0x01) << 4) | (si[13] >> 4)) + 1;
                    let total_samples = (u64::from(si[13] & 0x0F) << 32)
                        | (u64::from(si[14]) << 24)
                        | (u64::from(si[15]) << 16)
                        | (u64::from(si[16]) << 8)
                        | u64::from(si[17]);
                    fields.sample_rate_hz = sr;
                    fields.channels = ch;
                    fields.bits_per_sample = bps;
                    if sr > 0 && total_samples > 0 {
                        fields.duration_ms = ((u128::from(total_samples) * 1000) / u128::from(sr))
                            .min(u128::from(u64::MAX))
                            as u64;
                    }
                }
            }
            4 if blen <= 128 * 1024 => {
                // VORBIS_COMMENT block (bounded read!)
                let clen = blen.min(file_len.saturating_sub(payload_start)) as usize;
                if clen <= budget {
                    let mut vc = vec![0u8; clen];
                    if read_exact_bounded(r, &mut vc, &mut budget)? {
                        parse_vorbis_comments(&vc, &mut fields);
                    }
                }
            }
            _ => {
                // Skip PICTURE / SEEKTABLE / PADDING without loading into RAM!
            }
        }

        let Some(next_pos) = payload_start.checked_add(blen) else {
            break;
        };
        pos = next_pos;
        if is_last {
            break;
        }
    }

    if fields.duration_ms > 0 && file_len > 0 {
        let kbps = ((u128::from(file_len) * 8) / u128::from(fields.duration_ms))
            .min(u128::from(u32::MAX)) as u32;
        if kbps > 0 {
            fields.bitrate_kbps = Some(kbps);
        }
    }

    Ok(fields)
}

fn parse_vorbis_comments(data: &[u8], fields: &mut ParsedFields) {
    if data.len() < 4 {
        return;
    }
    let vendor_len = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let Some(mut pos) = 4usize.checked_add(vendor_len) else {
        return;
    };
    let Some(count_end) = pos.checked_add(4) else {
        return;
    };
    if count_end > data.len() {
        return;
    }
    let count = (u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
        as usize)
        .min(MAX_VORBIS_COMMENTS);
    pos = count_end;

    for _ in 0..count {
        let Some(len_end) = pos.checked_add(4) else {
            break;
        };
        if len_end > data.len() {
            break;
        }
        let len =
            u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos = len_end;
        let Some(end) = pos.checked_add(len) else {
            break;
        };
        if end > data.len() {
            break;
        }
        if len <= MAX_SINGLE_TAG_FRAME_BYTES
            && let Ok(kv) = std::str::from_utf8(&data[pos..end])
            && let Some((k, v)) = kv.split_once('=')
        {
            if k.eq_ignore_ascii_case("TITLE") {
                fields.title = sanitize_tag_string(v);
            } else if k.eq_ignore_ascii_case("ARTIST") {
                fields.artist = sanitize_tag_string(v);
            } else if k.eq_ignore_ascii_case("ALBUM") {
                fields.album = sanitize_tag_string(v);
            } else if k.eq_ignore_ascii_case("TRACKNUMBER") {
                fields.track_number = parse_track_number(v);
            } else if k.eq_ignore_ascii_case("DATE") || k.eq_ignore_ascii_case("YEAR") {
                fields.year = parse_year(v);
            }
        }
        pos = end;
    }
}
