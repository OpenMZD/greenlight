//! Streaming 48 kHz Stereo PCM Decoder, Linear Resampler & Software Polite-Ducking Scaler.
//!
//! Safety & Audio Architecture Invariants:
//! - Streams audio in small bounded chunks (`DEFAULT_CHUNK_FRAMES = 960` = 20 ms @ 48 kHz);
//!   never loads full audio files into RAM on the 1 GiB CMU.
//! - Native zero-dependency `WavPcmSource` supports 8/16/24/32-bit PCM, IEEE 32-bit float
//!   (sanitizing `NaN`/`Inf` to silence), and `WAVE_FORMAT_EXTENSIBLE`, mono or stereo.
//! - `ResamplingPcmStage` resamples any `8..=384 kHz` source to Mazda's native 48 kHz stereo
//!   `i16` stream with zero per-chunk heap allocations and a zero-copy 48 kHz fast path.
//! - `apply_duck_db_in_place` attenuates ONLY the USB media PCM buffer in software — NEVER
//!   touches the shared TLV320 hardware master DAC volume (preserving Nav/Alerts headroom).

mod resample;
mod wav;

pub use resample::ResamplingPcmStage;
pub use wav::WavPcmSource;

use crate::metadata::{AudioFormat, TrackMetadata};
use crate::scanner::{OpenRejectReason, ScannerConfig, open_audio_file_within_config};
use std::fs::File;
use std::io;

/// Native hardware DAC sample rate for Mazda Gen-1 TLV320AIC3106 (48 kHz).
pub const TARGET_SAMPLE_RATE_HZ: u32 = 48_000;
/// Native hardware DAC channel count (interleaved stereo L/R).
pub const TARGET_CHANNELS: u8 = 2;
/// Standard streaming pump chunk: 20 ms @ 48 kHz = 960 stereo frames (1,920 `i16` samples).
pub const DEFAULT_CHUNK_FRAMES: usize = 960;
/// Hard ceiling on frames processed in a single decode/resample call (100 ms @ 48 kHz).
pub const MAX_DECODE_CHUNK_FRAMES: usize = 4_800;
/// Minimum accepted input sample rate (8 kHz).
pub const MIN_SOURCE_SAMPLE_RATE_HZ: u32 = 8_000;
/// Maximum accepted input sample rate (384 kHz).
pub const MAX_SOURCE_SAMPLE_RATE_HZ: u32 = 384_000;

/// Streaming decoded stereo `i16` PCM source at its native sample rate.
pub trait PcmSource: Send {
    /// Native sample rate of this source in Hz (`8_000..=384_000`).
    fn sample_rate_hz(&self) -> u32;
    /// Total duration of the source in milliseconds.
    fn duration_ms(&self) -> u64;
    /// Current playback cursor in milliseconds.
    fn position_ms(&self) -> u64;
    /// Seek to `target_ms` (clamped to `[0, duration_ms]`), returning the actual position in ms.
    fn seek_ms(&mut self, target_ms: u64) -> io::Result<u64>;
    /// Decode up to `out_interleaved.len() / 2` stereo frames into `out_interleaved`.
    /// Returns the number of stereo frames written (`0` indicates clean EOF).
    fn read_stereo_i16(&mut self, out_interleaved: &mut [i16]) -> io::Result<usize>;
}

/// Pluggable decoder factory turning an indexed [`TrackMetadata`] into a streaming [`PcmSource`].
///
/// Ships with [`BuiltinWavDecoder`] (zero external runtime deps) while providing a clean seam
/// for external or pure-Rust FLAC/MP3 streaming decoders and deterministic test generators.
pub trait PcmSourceFactory: Send {
    fn open(&self, track: &TrackMetadata) -> io::Result<Box<dyn PcmSource>>;
}

/// Apply software polite-ducking attenuation (`0..=60` dB) directly to the USB media PCM buffer
/// using deterministic Q15 fixed-point scaling (never touches shared TLV320 master DAC volume).
pub fn apply_duck_db_in_place(pcm: &mut [i16], duck_db: u8) {
    if duck_db == 0 || pcm.is_empty() {
        return;
    }
    if duck_db >= 60 {
        pcm.fill(0);
        return;
    }
    let gain = 10.0_f64.powf(-f64::from(duck_db) / 20.0);
    let gain_q15 = (gain * 32768.0).round().clamp(0.0, 32768.0) as i32;
    for sample in pcm.iter_mut() {
        let scaled = (i32::from(*sample) * gain_q15) >> 15;
        *sample = scaled.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    }
}

/// Built-in zero-dependency decoder factory opening WAV files safely under [`ScannerConfig`]
/// (enforcing allowed USB mount prefixes, intermediate directory `O_NOFOLLOW`, distinct mount
/// device boundary, and same-filesystem `st_dev` isolation).
#[derive(Debug, Clone, Default)]
pub struct BuiltinWavDecoder {
    scanner_config: ScannerConfig,
}

impl BuiltinWavDecoder {
    pub fn with_config(scanner_config: ScannerConfig) -> Self {
        Self { scanner_config }
    }

    pub fn scanner_config(&self) -> &ScannerConfig {
        &self.scanner_config
    }
}

impl PcmSourceFactory for BuiltinWavDecoder {
    fn open(&self, track: &TrackMetadata) -> io::Result<Box<dyn PcmSource>> {
        match track.format {
            AudioFormat::Wav => {
                let (file, file_len) =
                    match open_audio_file_within_config(&track.path, &self.scanner_config)? {
                        Ok(pair) => pair,
                        Err(OpenRejectReason::Symlink) => {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "refusing to open symlink audio path",
                            ));
                        }
                        Err(OpenRejectReason::NonRegular) => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "refusing to open non-regular audio path",
                            ));
                        }
                        Err(OpenRejectReason::CrossDevice) => {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "audio path crossed filesystem boundary",
                            ));
                        }
                        Err(OpenRejectReason::Empty) => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "audio file is empty",
                            ));
                        }
                        Err(OpenRejectReason::Oversized) => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "audio file exceeds maximum allowed size",
                            ));
                        }
                    };
                let src: WavPcmSource<File> = WavPcmSource::new(file, file_len)?;
                Ok(Box::new(src))
            }
            AudioFormat::Flac | AudioFormat::Mp3 => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{} metadata indexed natively; attach a codec PcmSourceFactory for streaming PCM decode",
                    track.format.label()
                ),
            )),
        }
    }
}

/// Deterministic in-memory PCM generator for headless unit/integration tests and bench diagnostics.
#[derive(Debug, Clone)]
pub struct StaticPcmSource {
    sample_rate_hz: u32,
    total_frames: u64,
    current_frame: u64,
    freq_hz: f64,
    amplitude: f64,
}

impl StaticPcmSource {
    /// Generate a stereo sine wave at `freq_hz` with peak amplitude `amplitude` (`0.0..=1.0`).
    pub fn sine(sample_rate_hz: u32, duration_ms: u64, freq_hz: f64, amplitude: f64) -> Self {
        let sr = sample_rate_hz.clamp(MIN_SOURCE_SAMPLE_RATE_HZ, MAX_SOURCE_SAMPLE_RATE_HZ);
        let total_frames = ((u128::from(duration_ms) * u128::from(sr)) / 1000) as u64;
        let amp = if amplitude.is_finite() {
            amplitude.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let freq = if freq_hz.is_finite() && freq_hz >= 0.0 {
            freq_hz
        } else {
            0.0
        };
        Self {
            sample_rate_hz: sr,
            total_frames,
            current_frame: 0,
            freq_hz: freq,
            amplitude: amp,
        }
    }

    pub fn silence(sample_rate_hz: u32, duration_ms: u64) -> Self {
        Self::sine(sample_rate_hz, duration_ms, 0.0, 0.0)
    }
}

impl PcmSource for StaticPcmSource {
    fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    fn duration_ms(&self) -> u64 {
        ((u128::from(self.total_frames) * 1000) / u128::from(self.sample_rate_hz)) as u64
    }

    fn position_ms(&self) -> u64 {
        ((u128::from(self.current_frame) * 1000) / u128::from(self.sample_rate_hz)) as u64
    }

    fn seek_ms(&mut self, target_ms: u64) -> io::Result<u64> {
        let frame = ((u128::from(target_ms) * u128::from(self.sample_rate_hz)) / 1000)
            .min(u128::from(self.total_frames)) as u64;
        self.current_frame = frame;
        Ok(self.position_ms())
    }

    fn read_stereo_i16(&mut self, out_interleaved: &mut [i16]) -> io::Result<usize> {
        let max_frames = (out_interleaved.len() / 2).min(MAX_DECODE_CHUNK_FRAMES);
        let remaining = self.total_frames.saturating_sub(self.current_frame);
        let count = (max_frames as u64).min(remaining) as usize;
        let two_pi = std::f64::consts::TAU;
        let sr = f64::from(self.sample_rate_hz);

        for i in 0..count {
            let t = (self.current_frame + i as u64) as f64 / sr;
            let sample = if self.amplitude == 0.0 {
                0i16
            } else {
                let s = (two_pi * self.freq_hz * t).sin() * self.amplitude * 32767.0;
                s.round().clamp(-32768.0, 32767.0) as i16
            };
            out_interleaved[i * 2] = sample;
            out_interleaved[i * 2 + 1] = sample;
        }
        self.current_frame += count as u64;
        Ok(count)
    }
}
