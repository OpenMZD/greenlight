//! Zero-dependency, strictly bounded streaming RIFF/WAVE PCM decoder.

use super::{
    DEFAULT_CHUNK_FRAMES, MAX_DECODE_CHUNK_FRAMES, MAX_SOURCE_SAMPLE_RATE_HZ,
    MIN_SOURCE_SAMPLE_RATE_HZ, PcmSource,
};
use std::io::{self, Read, Seek, SeekFrom};

const MAX_RIFF_CHUNKS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WavSampleEncoding {
    PcmU8,
    PcmS16,
    PcmS24,
    PcmS32,
    Float32,
}

/// Zero-dependency, strictly bounded streaming WAV decoder.
pub struct WavPcmSource<R: Read + Seek + Send> {
    reader: R,
    sample_rate_hz: u32,
    channels: u8,
    block_align: u16,
    encoding: WavSampleEncoding,
    data_start: u64,
    total_frames: u64,
    current_frame: u64,
    raw_scratch: Vec<u8>,
}

impl<R: Read + Seek + Send> WavPcmSource<R> {
    /// Parse RIFF/WAVE headers from `reader` (bounded by `file_len`) and position at frame 0.
    pub fn new(mut reader: R, file_len: u64) -> io::Result<Self> {
        reader.seek(SeekFrom::Start(0))?;
        let mut riff = [0u8; 12];
        reader.read_exact(&mut riff)?;
        if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a valid RIFF/WAVE stream",
            ));
        }

        let mut fmt_parsed = false;
        let mut sample_rate_hz = 0u32;
        let mut channels = 0u8;
        let mut block_align = 0u16;
        let mut encoding = WavSampleEncoding::PcmS16;

        let mut data_start = 0u64;
        let mut data_len = 0u64;
        let mut data_found = false;

        let mut pos = 12u64;
        for _ in 0..MAX_RIFF_CHUNKS {
            if pos.saturating_add(8) > file_len {
                break;
            }
            reader.seek(SeekFrom::Start(pos))?;
            let mut chdr = [0u8; 8];
            if reader.read_exact(&mut chdr).is_err() {
                break;
            }
            let cid = &chdr[0..4];
            let clen = u64::from(u32::from_le_bytes([chdr[4], chdr[5], chdr[6], chdr[7]]));
            let payload_start = pos + 8;
            let available = file_len.saturating_sub(payload_start);
            let bounded_len = clen.min(available);

            match cid {
                b"fmt " if bounded_len >= 16 => {
                    let read_len = bounded_len.min(64) as usize;
                    let mut fmt = [0u8; 64];
                    reader.read_exact(&mut fmt[..read_len])?;

                    let mut fmt_tag = u16::from_le_bytes([fmt[0], fmt[1]]);
                    let ch = u16::from_le_bytes([fmt[2], fmt[3]]);
                    let sr = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
                    let ba = u16::from_le_bytes([fmt[12], fmt[13]]);
                    let bps = u16::from_le_bytes([fmt[14], fmt[15]]);

                    // WAVE_FORMAT_EXTENSIBLE (0xFFFE): validate cbSize >= 22 and the 14-byte
                    // KSDATAFORMAT_SUBTYPE GUID tail before extracting the 2-byte SubFormat tag.
                    const KSDATAFORMAT_SUBTYPE_TAIL: [u8; 14] = [
                        0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
                        0x9B, 0x71,
                    ];
                    if fmt_tag == 0xFFFE {
                        if read_len < 40 {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "truncated WAVE_FORMAT_EXTENSIBLE fmt chunk",
                            ));
                        }
                        let cb_size = u16::from_le_bytes([fmt[16], fmt[17]]);
                        if cb_size < 22 || fmt[26..40] != KSDATAFORMAT_SUBTYPE_TAIL {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "unsupported WAVE_FORMAT_EXTENSIBLE SubFormat GUID",
                            ));
                        }
                        fmt_tag = u16::from_le_bytes([fmt[24], fmt[25]]);
                    }

                    if ch != 1 && ch != 2 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("unsupported WAV channel count: {ch}"),
                        ));
                    }
                    if !(MIN_SOURCE_SAMPLE_RATE_HZ..=MAX_SOURCE_SAMPLE_RATE_HZ).contains(&sr) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("unsupported WAV sample rate: {sr}"),
                        ));
                    }

                    let enc = match (fmt_tag, bps) {
                        (1, 8) => WavSampleEncoding::PcmU8,
                        (1, 16) => WavSampleEncoding::PcmS16,
                        (1, 24) => WavSampleEncoding::PcmS24,
                        (1, 32) => WavSampleEncoding::PcmS32,
                        (3, 32) => WavSampleEncoding::Float32,
                        _ => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("unsupported WAV format tag={fmt_tag} bits={bps}"),
                            ));
                        }
                    };

                    let expected_bytes_per_frame = ch * (bps / 8);
                    if ba < expected_bytes_per_frame || ba > 32 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("invalid WAV block_align: {ba}"),
                        ));
                    }

                    sample_rate_hz = sr;
                    channels = ch as u8;
                    block_align = ba;
                    encoding = enc;
                    fmt_parsed = true;
                }
                b"data" => {
                    data_start = payload_start;
                    data_len = bounded_len;
                    data_found = true;
                }
                _ => {}
            }

            if fmt_parsed && data_found {
                break;
            }

            let padded = clen.saturating_add(clen & 1);
            let Some(next_pos) = payload_start.checked_add(padded) else {
                break;
            };
            if next_pos <= pos || next_pos > file_len {
                break;
            }
            pos = next_pos;
        }

        if !fmt_parsed || !data_found || block_align == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WAV missing required fmt or data chunk",
            ));
        }

        let total_frames = data_len / u64::from(block_align);
        reader.seek(SeekFrom::Start(data_start))?;

        Ok(Self {
            reader,
            sample_rate_hz,
            channels,
            block_align,
            encoding,
            data_start,
            total_frames,
            current_frame: 0,
            raw_scratch: Vec::with_capacity(DEFAULT_CHUNK_FRAMES * usize::from(block_align)),
        })
    }

    fn decode_sample(encoding: WavSampleEncoding, bytes: &[u8]) -> i16 {
        match encoding {
            WavSampleEncoding::PcmU8 => ((i16::from(bytes[0])) - 128) << 8,
            WavSampleEncoding::PcmS16 => i16::from_le_bytes([bytes[0], bytes[1]]),
            WavSampleEncoding::PcmS24 => {
                // Sign-extend 24-bit LE into i32 and shift down to 16-bit.
                let val = (i32::from(bytes[2] as i8) << 16)
                    | (i32::from(bytes[1]) << 8)
                    | i32::from(bytes[0]);
                (val >> 8) as i16
            }
            WavSampleEncoding::PcmS32 => {
                let val = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                (val >> 16) as i16
            }
            WavSampleEncoding::Float32 => {
                let f = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if !f.is_finite() {
                    0
                } else {
                    (f.clamp(-1.0, 1.0) * 32767.0).round() as i16
                }
            }
        }
    }

    fn bytes_per_sample(encoding: WavSampleEncoding) -> usize {
        match encoding {
            WavSampleEncoding::PcmU8 => 1,
            WavSampleEncoding::PcmS16 => 2,
            WavSampleEncoding::PcmS24 => 3,
            WavSampleEncoding::PcmS32 | WavSampleEncoding::Float32 => 4,
        }
    }

    fn frames_to_ms(&self, frames: u64) -> u64 {
        ((u128::from(frames) * 1000) / u128::from(self.sample_rate_hz)).min(u128::from(u64::MAX))
            as u64
    }
}

impl<R: Read + Seek + Send> PcmSource for WavPcmSource<R> {
    fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    fn duration_ms(&self) -> u64 {
        self.frames_to_ms(self.total_frames)
    }

    fn position_ms(&self) -> u64 {
        self.frames_to_ms(self.current_frame)
    }

    fn seek_ms(&mut self, target_ms: u64) -> io::Result<u64> {
        let target_frame = ((u128::from(target_ms) * u128::from(self.sample_rate_hz)) / 1000)
            .min(u128::from(self.total_frames)) as u64;
        let byte_off = target_frame
            .checked_mul(u64::from(self.block_align))
            .and_then(|o| self.data_start.checked_add(o))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek offset overflow"))?;
        self.reader.seek(SeekFrom::Start(byte_off))?;
        self.current_frame = target_frame;
        Ok(self.position_ms())
    }

    fn read_stereo_i16(&mut self, out_interleaved: &mut [i16]) -> io::Result<usize> {
        let req_frames = (out_interleaved.len() / 2).min(MAX_DECODE_CHUNK_FRAMES);
        if req_frames == 0 || self.current_frame >= self.total_frames {
            return Ok(0);
        }

        let remaining = self.total_frames - self.current_frame;
        let frames_to_read = (req_frames as u64).min(remaining) as usize;
        let ba = usize::from(self.block_align);
        let bytes_needed = frames_to_read * ba;
        self.raw_scratch.resize(bytes_needed, 0);

        let mut total_read = 0usize;
        while total_read < bytes_needed {
            match self.reader.read(&mut self.raw_scratch[total_read..]) {
                Ok(0) => break,
                Ok(n) => total_read += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }

        let complete_frames = total_read / ba;
        let bps = Self::bytes_per_sample(self.encoding);
        for f in 0..complete_frames {
            let base = f * ba;
            let left = Self::decode_sample(self.encoding, &self.raw_scratch[base..base + bps]);
            let right = if self.channels == 2 {
                Self::decode_sample(self.encoding, &self.raw_scratch[base + bps..base + 2 * bps])
            } else {
                left
            };
            out_interleaved[f * 2] = left;
            out_interleaved[f * 2 + 1] = right;
        }

        self.current_frame += complete_frames as u64;
        Ok(complete_frames)
    }
}
