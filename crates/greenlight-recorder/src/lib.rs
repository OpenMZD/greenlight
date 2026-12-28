//! Greenlight OS Black-Box Flight Recorder & Deterministic Replay Library
//!
//! Zero-hot-path-stall event logging, power-loss-safe CRC32-framed `.glrec` storage,
//! lock-free 16 MiB `/dev/shm/greenlight-h264-ring` raw H.264 bitstream capture, and
//! `.glvid` video replay container support.

mod events;
mod glrec;
mod glvid;

pub use events::{FLIGHTREC_SOCK_PATH, FlightEmitter, FlightEvent, FlightRecord, mono_us};
pub use glrec::{GLREC_BLOCK_MAGIC, GlrecWriter, crc32_ieee, read_glrec};
pub use glvid::{
    GLVID_FILE_MAGIC, GlvidClip, GlvidFrame, H264_CLIP_TARGET_US, H264_ENTRY_MAGIC,
    H264_FLAG_HAS_SPS, H264_FLAG_IDR, H264_FORWARD_IDR_TRIM_US, H264_IDR_LOOKBACK_US,
    H264_RING_DATA_BYTES, H264_RING_HEADER_BYTES, H264_RING_MAGIC, H264_RING_SHM_PATH,
    H264_RING_TOTAL_BYTES, H264_WRAP_MAGIC, H264RingHeader, h264_ring_snapshot_read_len,
    read_glvid, snapshot_h264_ring_bytes, write_glvid, write_h264_ring_snapshot,
};

#[cfg(test)]
mod tests;
