//! Streaming zero-alloc linear resampler to Mazda's native 48 kHz stereo PCM rate.

use super::{
    MAX_DECODE_CHUNK_FRAMES, MAX_SOURCE_SAMPLE_RATE_HZ, MIN_SOURCE_SAMPLE_RATE_HZ, PcmSource,
    TARGET_SAMPLE_RATE_HZ,
};
use std::io;

const RESAMPLE_SRC_FRAMES: usize = 1_024;

/// Streaming linear resampler adapting any `8..=384 kHz` [`PcmSource`] to Mazda's native
/// 48 kHz stereo `i16` output with zero per-chunk heap allocations.
pub struct ResamplingPcmStage {
    source: Box<dyn PcmSource>,
    src_rate: u32,
    step: f64,
    src_buf: Vec<i16>,
    src_frames: usize,
    src_pos: f64,
    src_eof: bool,
}

impl ResamplingPcmStage {
    pub fn new(source: Box<dyn PcmSource>) -> io::Result<Self> {
        let src_rate = source.sample_rate_hz();
        if !(MIN_SOURCE_SAMPLE_RATE_HZ..=MAX_SOURCE_SAMPLE_RATE_HZ).contains(&src_rate) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("source sample rate out of bounds: {src_rate} Hz"),
            ));
        }
        let step = f64::from(src_rate) / f64::from(TARGET_SAMPLE_RATE_HZ);
        let src_buf = if src_rate == TARGET_SAMPLE_RATE_HZ {
            Vec::new()
        } else {
            vec![0i16; RESAMPLE_SRC_FRAMES * 2]
        };
        Ok(Self {
            source,
            src_rate,
            step,
            src_buf,
            src_frames: 0,
            src_pos: 0.0,
            src_eof: false,
        })
    }

    pub fn source_sample_rate_hz(&self) -> u32 {
        self.src_rate
    }

    pub fn duration_ms(&self) -> u64 {
        self.source.duration_ms()
    }

    pub fn position_ms(&self) -> u64 {
        if self.src_rate == TARGET_SAMPLE_RATE_HZ {
            return self.source.position_ms();
        }
        let buffered_frames = (self.src_frames as f64 - self.src_pos).max(0.0) as u64;
        let buffered_ms = (u128::from(buffered_frames) * 1000 / u128::from(self.src_rate)) as u64;
        self.source.position_ms().saturating_sub(buffered_ms)
    }

    pub fn seek_ms(&mut self, target_ms: u64) -> io::Result<u64> {
        let actual = self.source.seek_ms(target_ms)?;
        self.src_frames = 0;
        self.src_pos = 0.0;
        self.src_eof = false;
        Ok(actual)
    }

    /// Read up to `out_interleaved.len() / 2` stereo frames at 48,000 Hz.
    /// Returns the number of stereo frames written (`0` = EOF).
    pub fn read_48k_stereo_i16(&mut self, out_interleaved: &mut [i16]) -> io::Result<usize> {
        let max_frames = (out_interleaved.len() / 2).min(MAX_DECODE_CHUNK_FRAMES);
        if max_frames == 0 {
            return Ok(0);
        }

        // Zero-overhead fast path for native 48 kHz tracks.
        if self.src_rate == TARGET_SAMPLE_RATE_HZ {
            return self
                .source
                .read_stereo_i16(&mut out_interleaved[..max_frames * 2]);
        }

        let mut written = 0usize;
        while written < max_frames {
            let mut idx = self.src_pos.floor() as usize;

            if idx + 1 >= self.src_frames && !self.src_eof {
                let keep_from = idx.min(self.src_frames);
                let remaining = self.src_frames - keep_from;
                if keep_from > 0 && remaining > 0 {
                    self.src_buf
                        .copy_within(keep_from * 2..self.src_frames * 2, 0);
                }
                self.src_frames = remaining;
                self.src_pos = (self.src_pos - keep_from as f64).max(0.0);

                let space = RESAMPLE_SRC_FRAMES - self.src_frames;
                if space > 0 {
                    let read_frames = self.source.read_stereo_i16(
                        &mut self.src_buf[self.src_frames * 2..(self.src_frames + space) * 2],
                    )?;
                    if read_frames == 0 {
                        self.src_eof = true;
                    } else {
                        self.src_frames += read_frames;
                    }
                }
                idx = self.src_pos.floor() as usize;
            }

            if idx + 1 < self.src_frames {
                let frac = (self.src_pos - idx as f64).clamp(0.0, 1.0);
                let l0 = f64::from(self.src_buf[idx * 2]);
                let r0 = f64::from(self.src_buf[idx * 2 + 1]);
                let l1 = f64::from(self.src_buf[(idx + 1) * 2]);
                let r1 = f64::from(self.src_buf[(idx + 1) * 2 + 1]);

                out_interleaved[written * 2] =
                    (l0 + (l1 - l0) * frac).round().clamp(-32768.0, 32767.0) as i16;
                out_interleaved[written * 2 + 1] =
                    (r0 + (r1 - r0) * frac).round().clamp(-32768.0, 32767.0) as i16;
                written += 1;
                self.src_pos += self.step;
            } else if self.src_eof {
                if idx < self.src_frames {
                    out_interleaved[written * 2] = self.src_buf[idx * 2];
                    out_interleaved[written * 2 + 1] = self.src_buf[idx * 2 + 1];
                    written += 1;
                    self.src_pos = self.src_frames as f64;
                }
                break;
            }
        }

        Ok(written)
    }
}
