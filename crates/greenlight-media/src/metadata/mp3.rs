//! MP3 metadata parser (`ID3v2.2`/`2.3`/`2.4`, trailing `ID3v1`, MPEG Layer III & Xing VBR).

use super::{
    MAX_SINGLE_TAG_FRAME_BYTES, MAX_TAG_READ_BYTES, ParsedFields, decode_latin1_or_utf8,
    parse_track_number, parse_year, read_exact_bounded, sanitize_tag_string,
};
use std::io::{self, Read, Seek, SeekFrom};

/// Maximum ID3v2 frames inspected in one tag header.
const MAX_ID3_FRAMES: usize = 256;
/// Maximum bytes scanned after ID3v2 header looking for the first MPEG audio sync frame.
const MAX_MP3_SYNC_SCAN_BYTES: usize = 16 * 1024;

fn decode_synchsafe_u32(b: [u8; 4]) -> Option<u32> {
    if (b[0] | b[1] | b[2] | b[3]) & 0x80 != 0 {
        return None;
    }
    Some(
        (u32::from(b[0]) << 21)
            | (u32::from(b[1]) << 14)
            | (u32::from(b[2]) << 7)
            | u32::from(b[3]),
    )
}

pub(super) fn parse_mp3<R: Read + Seek>(r: &mut R, file_len: u64) -> io::Result<ParsedFields> {
    let mut fields = ParsedFields::default();
    let mut budget = MAX_TAG_READ_BYTES;
    let mut audio_start = 0u64;
    let mut has_id3v2 = false;

    // Check ID3v2 header
    let mut hdr = [0u8; 10];
    if file_len >= 10 && read_exact_bounded(r, &mut hdr, &mut budget)? && &hdr[0..3] == b"ID3" {
        let ver_major = hdr[3];
        let flags = hdr[5];
        if (2..=4).contains(&ver_major)
            && let Some(tag_size) = decode_synchsafe_u32([hdr[6], hdr[7], hdr[8], hdr[9]])
        {
            has_id3v2 = true;
            let tag_end = (10u64.saturating_add(u64::from(tag_size))).min(file_len);
            audio_start = tag_end;
            let mut pos = 10u64;

            // Skip optional ID3v2.3/v2.4 extended header
            if (flags & 0x40) != 0
                && ver_major >= 3
                && pos.checked_add(4).is_some_and(|e| e <= tag_end)
            {
                r.seek(SeekFrom::Start(pos))?;
                let mut ex = [0u8; 4];
                if read_exact_bounded(r, &mut ex, &mut budget)? {
                    let ext_sz = if ver_major == 4 {
                        decode_synchsafe_u32(ex).unwrap_or(0)
                    } else {
                        u32::from_be_bytes(ex).saturating_add(4)
                    };
                    pos = pos.saturating_add(u64::from(ext_sz)).min(tag_end);
                }
            }

            let tag_unsync = (flags & 0x80) != 0;
            parse_id3v2_frames(
                r,
                ver_major,
                tag_unsync,
                pos,
                tag_end,
                &mut budget,
                &mut fields,
            )?;
        }
    }

    // Fallback: trailing 128-byte ID3v1 tag when no ID3v2 text metadata was found
    let mut audio_end = file_len;
    let mut has_id3v1 = false;
    if file_len >= 128 {
        r.seek(SeekFrom::Start(file_len - 128))?;
        let mut tail = [0u8; 128];
        if read_exact_bounded(r, &mut tail, &mut budget)? && &tail[0..3] == b"TAG" {
            has_id3v1 = true;
            audio_end = file_len - 128;
            if !has_id3v2 || fields.title.is_none() {
                fields.title = fields
                    .title
                    .or_else(|| sanitize_tag_string(&decode_latin1_or_utf8(&tail[3..33])));
            }
            if !has_id3v2 || fields.artist.is_none() {
                fields.artist = fields
                    .artist
                    .or_else(|| sanitize_tag_string(&decode_latin1_or_utf8(&tail[33..63])));
            }
            if !has_id3v2 || fields.album.is_none() {
                fields.album = fields
                    .album
                    .or_else(|| sanitize_tag_string(&decode_latin1_or_utf8(&tail[63..93])));
            }
            if fields.year.is_none() {
                fields.year = parse_year(&decode_latin1_or_utf8(&tail[93..97]));
            }
            if fields.track_number.is_none() && tail[125] == 0 && tail[126] != 0 {
                fields.track_number = Some(u16::from(tail[126]));
            }
        }
    }

    // Scan first MPEG audio frame header (bounded <= 16 KiB) for sample rate, bitrate, VBR Xing
    if audio_start < audio_end {
        r.seek(SeekFrom::Start(audio_start))?;
        let scan_len = (audio_end - audio_start)
            .min(MAX_MP3_SYNC_SCAN_BYTES as u64)
            .min(budget as u64) as usize;
        if scan_len >= 4 {
            let mut scan = vec![0u8; scan_len];
            if read_exact_bounded(r, &mut scan, &mut budget)? {
                parse_mpeg_audio_props(&scan, audio_end.saturating_sub(audio_start), &mut fields);
            }
        }
    }

    if !has_id3v2 && !has_id3v1 && fields.sample_rate_hz == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a valid MP3 stream (missing ID3 tag and MPEG audio sync)",
        ));
    }

    Ok(fields)
}

fn deunsync_id3(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        out.push(raw[i]);
        if raw[i] == 0xFF && i + 1 < raw.len() && raw[i + 1] == 0x00 {
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn parse_id3v2_frames<R: Read + Seek>(
    r: &mut R,
    ver_major: u8,
    tag_unsync: bool,
    mut pos: u64,
    tag_end: u64,
    budget: &mut usize,
    fields: &mut ParsedFields,
) -> io::Result<()> {
    let hdr_size = if ver_major == 2 { 6u64 } else { 10u64 };

    for _ in 0..MAX_ID3_FRAMES {
        if pos.checked_add(hdr_size).is_none_or(|e| e > tag_end) {
            break;
        }
        r.seek(SeekFrom::Start(pos))?;
        let mut fhdr = [0u8; 10];
        if !read_exact_bounded(r, &mut fhdr[..hdr_size as usize], budget)? {
            break;
        }
        // Padding zeros mark end of ID3v2 frames
        if fhdr[0] == 0 {
            break;
        }

        let (frame_id, frame_size) = if ver_major == 2 {
            let id = &fhdr[0..3];
            let sz = u32::from_be_bytes([0, fhdr[3], fhdr[4], fhdr[5]]);
            (id, sz)
        } else {
            let id = &fhdr[0..4];
            let sz = if ver_major == 4 {
                match decode_synchsafe_u32([fhdr[4], fhdr[5], fhdr[6], fhdr[7]]) {
                    Some(v) => v,
                    None => break,
                }
            } else {
                u32::from_be_bytes([fhdr[4], fhdr[5], fhdr[6], fhdr[7]])
            };
            (id, sz)
        };

        let payload_start = pos + hdr_size;
        let Some(next_pos) = payload_start.checked_add(u64::from(frame_size)) else {
            break;
        };
        if next_pos > tag_end {
            break;
        }

        let is_target_text = matches!(
            frame_id,
            b"TIT2"
                | b"TPE1"
                | b"TALB"
                | b"TRCK"
                | b"TYER"
                | b"TDRC"
                | b"TT2"
                | b"TP1"
                | b"TAL"
                | b"TRK"
                | b"TYE"
        );

        let skip_encoded_frame = if ver_major == 3 {
            // Skip compressed (0x80) or encrypted (0x40) ID3v2.3 frames
            (fhdr[9] & 0xC0) != 0
        } else if ver_major == 4 {
            // Skip compressed (0x08) or encrypted (0x04) ID3v2.4 frames
            (fhdr[9] & 0x0C) != 0
        } else {
            false
        };
        let has_v24_dli = ver_major == 4 && (fhdr[9] & 0x01) != 0;
        let frame_unsync = tag_unsync || (ver_major == 4 && (fhdr[9] & 0x02) != 0);

        if is_target_text
            && !skip_encoded_frame
            && frame_size > 0
            && (frame_size as usize) <= MAX_SINGLE_TAG_FRAME_BYTES
        {
            let sz = frame_size as usize;
            if sz <= *budget {
                let mut fbuf = vec![0u8; sz];
                if read_exact_bounded(r, &mut fbuf, budget)? {
                    let clean_buf;
                    let payload: &[u8] = if frame_unsync {
                        clean_buf = deunsync_id3(&fbuf);
                        &clean_buf
                    } else {
                        &fbuf
                    };
                    let text_slice = if has_v24_dli && payload.len() > 4 {
                        &payload[4..]
                    } else {
                        payload
                    };
                    let decoded = decode_id3_text(text_slice);
                    match frame_id {
                        b"TIT2" | b"TT2" => fields.title = sanitize_tag_string(&decoded),
                        b"TPE1" | b"TP1" => fields.artist = sanitize_tag_string(&decoded),
                        b"TALB" | b"TAL" => fields.album = sanitize_tag_string(&decoded),
                        b"TRCK" | b"TRK" => fields.track_number = parse_track_number(&decoded),
                        b"TYER" | b"TDRC" | b"TYE" => fields.year = parse_year(&decoded),
                        _ => {}
                    }
                }
            }
        }
        // Binary frames (APIC album art, PRIV, GEOB) are skipped cleanly via next seek!
        pos = next_pos;
    }

    Ok(())
}

fn decode_id3_text(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let enc = raw[0];
    let body = &raw[1..];
    match enc {
        0 => {
            // ISO-8859-1 (Latin-1)
            let end = body.iter().position(|&b| b == 0).unwrap_or(body.len());
            body[..end].iter().map(|&b| char::from(b)).collect()
        }
        1 => {
            // UTF-16 with BOM
            if body.len() < 2 {
                return String::new();
            }
            let (be, data) = match (body[0], body[1]) {
                (0xFE, 0xFF) => (true, &body[2..]),
                (0xFF, 0xFE) => (false, &body[2..]),
                _ => (false, body),
            };
            decode_utf16_bytes(data, be)
        }
        2 => {
            // UTF-16BE without BOM
            decode_utf16_bytes(body, true)
        }
        3 => {
            // UTF-8
            let end = body.iter().position(|&b| b == 0).unwrap_or(body.len());
            String::from_utf8_lossy(&body[..end]).into_owned()
        }
        _ => decode_latin1_or_utf8(body),
    }
}

fn decode_utf16_bytes(data: &[u8], big_endian: bool) -> String {
    let mut units = Vec::with_capacity(data.len() / 2);
    for pair in data.as_chunks::<2>().0 {
        let u = if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        };
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

fn parse_mpeg_audio_props(scan: &[u8], audio_bytes: u64, fields: &mut ParsedFields) {
    const MPEG1_L3_BITRATES: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const MPEG2_L3_BITRATES: [u32; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const MPEG1_SR: [u32; 4] = [44_100, 48_000, 32_000, 0];
    const MPEG2_SR: [u32; 4] = [22_050, 24_000, 16_000, 0];
    const MPEG25_SR: [u32; 4] = [11_025, 12_000, 8_000, 0];

    for i in 0..scan.len().saturating_sub(3) {
        if scan[i] != 0xFF || (scan[i + 1] & 0xE0) != 0xE0 {
            continue;
        }
        let ver_bits = (scan[i + 1] >> 3) & 0x03;
        let layer_bits = (scan[i + 1] >> 1) & 0x03;
        let br_idx = ((scan[i + 2] >> 4) & 0x0F) as usize;
        let sr_idx = ((scan[i + 2] >> 2) & 0x03) as usize;
        let chan_mode = (scan[i + 3] >> 6) & 0x03;

        // Require Layer III (0b01) and valid MPEG version (!= 0b01)
        if ver_bits == 1 || layer_bits != 1 {
            continue;
        }
        let sr = match ver_bits {
            3 => MPEG1_SR[sr_idx],
            2 => MPEG2_SR[sr_idx],
            0 => MPEG25_SR[sr_idx],
            _ => 0,
        };
        let bitrate_kbps = if ver_bits == 3 {
            MPEG1_L3_BITRATES[br_idx]
        } else {
            MPEG2_L3_BITRATES[br_idx]
        };
        if sr == 0 || bitrate_kbps == 0 {
            continue;
        }

        let channels = if chan_mode == 3 { 1 } else { 2 };
        let samples_per_frame = if ver_bits == 3 { 1152u64 } else { 576u64 };

        fields.sample_rate_hz = sr;
        fields.channels = channels;
        fields.bits_per_sample = 16;
        fields.bitrate_kbps = Some(bitrate_kbps);

        // Check for Xing / Info VBR frame count header inside this first frame
        let side_info_len = match (ver_bits == 3, channels == 1) {
            (true, false) => 32usize,
            (false, true) => 9usize,
            (true, true) | (false, false) => 17usize,
        };
        let xing_off = i + 4 + side_info_len;
        if xing_off + 12 <= scan.len()
            && (&scan[xing_off..xing_off + 4] == b"Xing"
                || &scan[xing_off..xing_off + 4] == b"Info")
        {
            let xflags = u32::from_be_bytes([
                scan[xing_off + 4],
                scan[xing_off + 5],
                scan[xing_off + 6],
                scan[xing_off + 7],
            ]);
            if (xflags & 0x01) != 0 {
                let total_frames = u32::from_be_bytes([
                    scan[xing_off + 8],
                    scan[xing_off + 9],
                    scan[xing_off + 10],
                    scan[xing_off + 11],
                ]);
                if total_frames > 0 {
                    let total_samples = u128::from(total_frames) * u128::from(samples_per_frame);
                    fields.duration_ms =
                        ((total_samples * 1000) / u128::from(sr)).min(u128::from(u64::MAX)) as u64;
                    if fields.duration_ms > 0 {
                        let kbps = ((u128::from(audio_bytes) * 8) / u128::from(fields.duration_ms))
                            .min(u128::from(u32::MAX)) as u32;
                        if kbps > 0 {
                            fields.bitrate_kbps = Some(kbps);
                        }
                    }
                    return;
                }
            }
        }

        // CBR duration fallback: (audio_bytes * 8) / bitrate_kbps (in milliseconds)
        fields.duration_ms = ((u128::from(audio_bytes) * 8) / u128::from(bitrate_kbps))
            .min(u128::from(u64::MAX)) as u64;
        return;
    }
}
