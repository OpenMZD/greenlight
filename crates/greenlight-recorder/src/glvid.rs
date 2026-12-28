//! `.glvid` deterministic H.264 video replay container and lock-free `/dev/shm/greenlight-h264-ring` snapshotting.

use std::io::{self, Read, Write};

pub const H264_RING_SHM_PATH: &str = "/dev/shm/greenlight-h264-ring";
pub const GLVID_FILE_MAGIC: [u8; 8] = *b"GLVID001";

pub const H264_RING_MAGIC: u32 = 0x3152_4C47; // "GLR1"
pub const H264_ENTRY_MAGIC: u32 = 0x4652_4C47; // "GLRF"
pub const H264_WRAP_MAGIC: u32 = 0x5752_4C47; // "GLRW"
pub const H264_RING_HEADER_BYTES: usize = 4096;
pub const H264_RING_DATA_BYTES: usize = 16 * 1024 * 1024;
pub const H264_RING_TOTAL_BYTES: usize = H264_RING_HEADER_BYTES + H264_RING_DATA_BYTES;
pub const H264_FLAG_IDR: u32 = 1 << 0;
pub const H264_FLAG_HAS_SPS: u32 = 1 << 1;

/// Nominal incident clip duration before the latest captured frame (20 s).
pub const H264_CLIP_TARGET_US: u64 = 20_000_000;
/// Maximum extra backward scan before `cutoff` when looking for an IDR keyframe
/// (caps total incident clip length at 30 s even if only a session-start IDR exists).
pub const H264_IDR_LOOKBACK_US: u64 = 10_000_000;
/// Maximum leading P-frame duration to trim forward to an in-window IDR keyframe.
/// Late IDRs further into the window do NOT amputate pre-incident footage.
pub const H264_FORWARD_IDR_TRIM_US: u64 = 3_000_000;

/// One frame in a `.glvid` deterministic video replay file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlvidFrame {
    pub mono_us: u64,
    pub seq: u32,
    pub flags: u32,
    pub data: Vec<u8>,
}

/// Write a `.glvid` video replay file (`GLVID001` header + SPS/PPS + timestamped H.264 frames).
pub fn write_glvid<W: Write>(
    mut w: W,
    width: u16,
    height: u16,
    sps_pps: &[u8],
    frames: &[GlvidFrame],
) -> io::Result<()> {
    w.write_all(&GLVID_FILE_MAGIC)?;
    w.write_all(&width.to_le_bytes())?;
    w.write_all(&height.to_le_bytes())?;
    w.write_all(&(sps_pps.len() as u32).to_le_bytes())?;
    w.write_all(sps_pps)?;
    for f in frames {
        w.write_all(&f.mono_us.to_le_bytes())?;
        w.write_all(&f.seq.to_le_bytes())?;
        w.write_all(&f.flags.to_le_bytes())?;
        w.write_all(&(f.data.len() as u32).to_le_bytes())?;
        w.write_all(&f.data)?;
    }
    w.flush()
}

/// Parsed `.glvid` video clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlvidClip {
    pub width: u16,
    pub height: u16,
    pub sps_pps: Vec<u8>,
    pub frames: Vec<GlvidFrame>,
}

/// Read a `.glvid` video replay file cleanly (tolerates truncated final frame).
pub fn read_glvid<R: Read>(mut r: R) -> io::Result<GlvidClip> {
    let mut hdr = [0u8; 16];
    r.read_exact(&mut hdr)?;
    if hdr[0..8] != GLVID_FILE_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad GLVID magic",
        ));
    }
    let width = u16::from_le_bytes([hdr[8], hdr[9]]);
    let height = u16::from_le_bytes([hdr[10], hdr[11]]);
    let sps_len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    if sps_len > 65536 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized SPS/PPS",
        ));
    }
    let mut sps_pps = vec![0u8; sps_len];
    r.read_exact(&mut sps_pps)?;

    let mut frames = Vec::new();
    let mut fhdr = [0u8; 20];
    while r.read_exact(&mut fhdr).is_ok() {
        let mono_us = u64::from_le_bytes(fhdr[0..8].try_into().unwrap());
        let seq = u32::from_le_bytes(fhdr[8..12].try_into().unwrap());
        let flags = u32::from_le_bytes(fhdr[12..16].try_into().unwrap());
        let len = u32::from_le_bytes(fhdr[16..20].try_into().unwrap()) as usize;
        if len == 0 || len > 2 * 1024 * 1024 {
            break;
        }
        let mut data = vec![0u8; len];
        if r.read_exact(&mut data).is_err() {
            break;
        }
        frames.push(GlvidFrame {
            mono_us,
            seq,
            flags,
            data,
        });
    }
    Ok(GlvidClip {
        width,
        height,
        sps_pps,
        frames,
    })
}

/// Shared-memory lock-free H.264 bitstream ring header (`4096` bytes at `/dev/shm/greenlight-h264-ring`).
/// Layout matches the C++ struct in `tools/greenlight-vpu/greenlight_vpu.cpp` byte-for-byte.
#[repr(C)]
pub struct H264RingHeader {
    pub magic: u32,
    pub version: u32,
    pub ring_size: u32,
    pub write_pos: u32,
    pub write_epoch: u64,
    pub total_frames: u64,
    pub width: u32,
    pub height: u32,
    pub sps_len: u32,
    pub reserved: u32,
    pub sps_data: [u8; 2048],
}

#[derive(Debug, Clone, Copy)]
struct RingFrameSpan {
    mono_us: u64,
    seq: u32,
    flags: u32,
    data_off: usize,
    data_len: usize,
}

struct ParsedRingSnapshot<'a> {
    width: u16,
    height: u16,
    sps_pps: &'a [u8],
    data: &'a [u8],
    frames: Vec<RingFrameSpan>,
}

/// Inspect the 4096-byte ring header and return the minimum byte count (`header + active data`)
/// needed to snapshot the ring. Before the ring wraps (`write_epoch <= ring_size`), only
/// `H264_RING_HEADER_BYTES + write_pos` bytes are needed instead of the full 16 MiB ring.
pub fn h264_ring_snapshot_read_len(hdr: &[u8], file_len: usize) -> Option<usize> {
    if hdr.len() < 48 || file_len < H264_RING_HEADER_BYTES + 24 {
        return None;
    }
    let magic = u32::from_le_bytes(hdr[0..4].try_into().ok()?);
    let version = u32::from_le_bytes(hdr[4..8].try_into().ok()?);
    let ring_size = u32::from_le_bytes(hdr[8..12].try_into().ok()?) as usize;
    let write_pos = u32::from_le_bytes(hdr[12..16].try_into().ok()?) as usize;
    let write_epoch = u64::from_le_bytes(hdr[16..24].try_into().ok()?);
    if magic != H264_RING_MAGIC || version != 1 || ring_size < 64 || write_pos > ring_size {
        return None;
    }
    let need_data = if write_epoch > ring_size as u64 {
        ring_size
    } else {
        write_pos
    };
    if need_data < 24 {
        return None;
    }
    let total = H264_RING_HEADER_BYTES.checked_add(need_data)?;
    if total > file_len || total > H264_RING_TOTAL_BYTES {
        return None;
    }
    Some(total)
}

fn parse_h264_ring_snapshot(buf: &[u8]) -> Option<ParsedRingSnapshot<'_>> {
    if buf.len() < H264_RING_HEADER_BYTES {
        return None;
    }
    let magic = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    let version = u32::from_le_bytes(buf[4..8].try_into().ok()?);
    let ring_size = u32::from_le_bytes(buf[8..12].try_into().ok()?) as usize;
    let write_pos = u32::from_le_bytes(buf[12..16].try_into().ok()?) as usize;
    let write_epoch = u64::from_le_bytes(buf[16..24].try_into().ok()?);
    let width = u32::from_le_bytes(buf[32..36].try_into().ok()?) as u16;
    let height = u32::from_le_bytes(buf[36..40].try_into().ok()?) as u16;
    let sps_len = (u32::from_le_bytes(buf[40..44].try_into().ok()?) as usize).min(2048);

    if magic != H264_RING_MAGIC || version != 1 || ring_size < 64 || write_pos > ring_size {
        return None;
    }
    let data = &buf[H264_RING_HEADER_BYTES..];
    let wrapped = write_epoch > ring_size as u64;
    if wrapped {
        if data.len() < ring_size {
            return None;
        }
    } else if data.len() < write_pos {
        return None;
    }
    let sps_pps = &buf[48..48 + sps_len];

    // Zero-copy index pass over `&buf`: collect lightweight `RingFrameSpan` descriptors
    // before slicing/copying any H.264 payloads so we never double-allocate the 16 MiB ring!
    let mut spans = Vec::new();
    let parse_range = |mut pos: usize, end: usize, out: &mut Vec<RingFrameSpan>| {
        while pos + 24 <= end {
            let emagic = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
            if emagic == H264_WRAP_MAGIC {
                break;
            }
            if emagic != H264_ENTRY_MAGIC {
                // Re-sync forward on 8-byte alignment if scanning post-wrap tail
                pos += 8;
                continue;
            }
            let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let mono_us = u64::from_le_bytes(data[pos + 8..pos + 16].try_into().unwrap());
            let seq = u32::from_le_bytes(data[pos + 16..pos + 20].try_into().unwrap());
            let flags = u32::from_le_bytes(data[pos + 20..pos + 24].try_into().unwrap());
            if len == 0 || len > 1024 * 1024 {
                break;
            }
            let total = (24 + len + 7) & !7;
            let Some(next_pos) = pos.checked_add(total) else {
                break;
            };
            if next_pos > end {
                break;
            }
            out.push(RingFrameSpan {
                mono_us,
                seq,
                flags,
                data_off: pos + 24,
                data_len: len,
            });
            pos = next_pos;
        }
    };

    if wrapped {
        let guard = (write_pos + 256 * 1024).min(ring_size);
        let tail_start = (guard + 7) & !7;
        if tail_start < ring_size {
            parse_range(tail_start, ring_size, &mut spans);
        }
    }
    parse_range(0, write_pos, &mut spans);

    // Ensure strictly increasing sequence numbers across any wrap boundary
    let mut clean: Vec<RingFrameSpan> = Vec::with_capacity(spans.len());
    for sp in spans {
        if clean.last().is_none_or(|prev| sp.seq > prev.seq) {
            clean.push(sp);
        }
    }

    // Cap incident clips to the last ~20 s (with at most 10 s backward IDR lookback -> 30 s hard
    // max) so a single session-start IDR from minutes ago NEVER bypasses the cap and dumps 16 MiB!
    let mut start_idx = 0usize;
    if let Some(last_ts) = clean.last().map(|f| f.mono_us) {
        let cutoff = last_ts.saturating_sub(H264_CLIP_TARGET_US);
        let earliest_idr = cutoff.saturating_sub(H264_IDR_LOOKBACK_US);
        if let Some(cut_idx) = clean.iter().position(|f| f.mono_us >= cutoff) {
            let mut found_idr = None;
            for idx in (0..=cut_idx).rev() {
                let f = clean[idx];
                if f.mono_us < earliest_idr {
                    break;
                }
                if (f.flags & H264_FLAG_IDR) != 0 {
                    found_idr = Some(idx);
                    break;
                }
            }
            start_idx = found_idr.unwrap_or(cut_idx);
        }
    }

    // Only trim leading P-frames forward to an in-window IDR if that IDR arrives within the
    // first 3 s of the kept window; otherwise preserve pre-incident P-frames (decodable with
    // `-flags2 +showall`) instead of amputating footage right before the trigger!
    if let Some(window_start_ts) = clean.get(start_idx).map(|f| f.mono_us) {
        let max_trim_ts = window_start_ts.saturating_add(H264_FORWARD_IDR_TRIM_US);
        if let Some(rel_idr) = clean[start_idx..]
            .iter()
            .take_while(|f| f.mono_us <= max_trim_ts)
            .position(|f| (f.flags & H264_FLAG_IDR) != 0)
        {
            start_idx += rel_idr;
        }
    }

    if start_idx > 0 {
        clean.drain(..start_idx);
    }

    Some(ParsedRingSnapshot {
        width: if width == 0 { 800 } else { width },
        height: if height == 0 { 480 } else { height },
        sps_pps,
        data,
        frames: clean,
    })
}

/// Stream a bounded 20–30 s `.glvid` snapshot directly from `&buf` to `w` with ZERO
/// per-frame payload cloning. Returns `Ok(Some((frame_count, payload_bytes)))` when frames
/// were written, or `Ok(None)` if the ring header is invalid or empty.
pub fn write_h264_ring_snapshot<W: Write>(
    buf: &[u8],
    mut w: W,
) -> io::Result<Option<(usize, usize)>> {
    let Some(parsed) = parse_h264_ring_snapshot(buf) else {
        return Ok(None);
    };
    if parsed.frames.is_empty() {
        return Ok(None);
    }
    w.write_all(&GLVID_FILE_MAGIC)?;
    w.write_all(&parsed.width.to_le_bytes())?;
    w.write_all(&parsed.height.to_le_bytes())?;
    w.write_all(&(parsed.sps_pps.len() as u32).to_le_bytes())?;
    w.write_all(parsed.sps_pps)?;

    let mut total_bytes = 0usize;
    for sp in &parsed.frames {
        let payload = &parsed.data[sp.data_off..sp.data_off + sp.data_len];
        w.write_all(&sp.mono_us.to_le_bytes())?;
        w.write_all(&sp.seq.to_le_bytes())?;
        w.write_all(&sp.flags.to_le_bytes())?;
        w.write_all(&(payload.len() as u32).to_le_bytes())?;
        w.write_all(payload)?;
        total_bytes += payload.len();
    }
    w.flush()?;
    Ok(Some((parsed.frames.len(), total_bytes)))
}

/// Snapshot intact H.264 frames from a raw ring buffer byte slice (`header + data`),
/// returning a bounded 20–30 s clip without cloning discarded frames' payloads!
pub fn snapshot_h264_ring_bytes(buf: &[u8]) -> Option<GlvidClip> {
    let parsed = parse_h264_ring_snapshot(buf)?;
    let frames = parsed
        .frames
        .iter()
        .map(|sp| GlvidFrame {
            mono_us: sp.mono_us,
            seq: sp.seq,
            flags: sp.flags,
            data: parsed.data[sp.data_off..sp.data_off + sp.data_len].to_vec(),
        })
        .collect();
    Some(GlvidClip {
        width: parsed.width,
        height: parsed.height,
        sps_pps: parsed.sps_pps.to_vec(),
        frames,
    })
}
