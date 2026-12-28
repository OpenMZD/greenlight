//! Bounded, Fuzz-Hardened USB Audio Metadata Parser (WAV RIFF/INFO, FLAC Vorbis, MP3 ID3v2/v1).
//!
//! Safety & Embedded CMU Invariants:
//! - Strictly bounded header/tag reads (`MAX_TAG_READ_BYTES = 256 KiB` total per file);
//!   oversized embedded album art (`APIC` / `PICTURE`) is skipped via seek without allocating.
//! - Zero `fs::read()` calls; never panics on truncated, corrupted, or adversarial byte streams.
//! - All tag strings are sanitized (control chars stripped, truncated cleanly on UTF-8 char
//!   boundaries to `<= MAX_TAG_STRING_BYTES = 128` bytes) with clean fallbacks to filename stem.
//! - Overflow-free `u128` duration calculations for 32-bit ARMv7 safety.

mod mp3;
mod wav_flac;

use mp3::parse_mp3;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use wav_flac::{parse_flac, parse_wav};

/// Hard cap on metadata bytes read into memory from a single audio file (256 KiB).
pub const MAX_TAG_READ_BYTES: usize = 256 * 1024;
/// Hard cap on sanitized metadata UTF-8 string length (title / artist / album).
pub const MAX_TAG_STRING_BYTES: usize = 128;
/// Maximum single Vorbis comment or ID3v2 text frame bytes decoded into memory.
const MAX_SINGLE_TAG_FRAME_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    Wav,
    Flac,
    Mp3,
}

impl AudioFormat {
    /// Detect supported audio format from a case-insensitive file extension.
    pub fn from_extension(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("wav") {
            Some(Self::Wav)
        } else if ext.eq_ignore_ascii_case("flac") {
            Some(Self::Flac)
        } else if ext.eq_ignore_ascii_case("mp3") {
            Some(Self::Mp3)
        } else {
            None
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::Mp3 => "MP3",
        }
    }
}

/// Complete sanitized metadata for one USB audio library track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackMetadata {
    pub path: PathBuf,
    pub file_name: String,
    pub format: AudioFormat,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_number: Option<u16>,
    pub year: Option<u16>,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
    pub bitrate_kbps: Option<u32>,
    pub duration_ms: u64,
    /// Human-readable badge formatted for Kodo Obsidian UI (e.g. `"24-BIT · FLAC"`, `"320 KBPS · MP3"`).
    pub format_badge: String,
}

impl TrackMetadata {
    fn compute_format_badge(
        format: AudioFormat,
        bits_per_sample: u8,
        bitrate_kbps: Option<u32>,
    ) -> String {
        match format {
            AudioFormat::Wav | AudioFormat::Flac => {
                if bits_per_sample > 0 {
                    format!("{bits_per_sample}-BIT · {}", format.label())
                } else {
                    format.label().into()
                }
            }
            AudioFormat::Mp3 => {
                if let Some(kbps) = bitrate_kbps.filter(|&k| k > 0) {
                    format!("{kbps} KBPS · MP3")
                } else {
                    "MP3".into()
                }
            }
        }
    }
}

/// Strip ASCII/Unicode control characters, trim whitespace, and truncate safely on a UTF-8
/// char boundary to `<= MAX_TAG_STRING_BYTES`.
pub fn sanitize_tag_string(raw: &str) -> Option<String> {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch == '\0' {
            break;
        }
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_TAG_STRING_BYTES {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn parse_track_number(s: &str) -> Option<u16> {
    let head = s.split('/').next()?.trim();
    head.parse::<u16>().ok().filter(|&n| n > 0)
}

fn parse_year(s: &str) -> Option<u16> {
    let digits: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .take(4)
        .collect();
    if digits.len() == 4 {
        digits
            .parse::<u16>()
            .ok()
            .filter(|&y| (1900..=2100).contains(&y))
    } else {
        None
    }
}

#[derive(Default)]
struct ParsedFields {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    track_number: Option<u16>,
    year: Option<u16>,
    sample_rate_hz: u32,
    channels: u8,
    bits_per_sample: u8,
    bitrate_kbps: Option<u32>,
    duration_ms: u64,
}

/// Parse metadata from any seekable reader (`File` or `Cursor<&[u8]>`) with strictly bounded reads.
pub fn parse_metadata_from_reader<R: Read + Seek>(
    reader: &mut R,
    path: &Path,
    file_len: u64,
) -> io::Result<TrackMetadata> {
    let format = AudioFormat::from_extension(path).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "unsupported audio extension")
    })?;

    reader.seek(SeekFrom::Start(0))?;
    let fields = match format {
        AudioFormat::Wav => parse_wav(reader, file_len)?,
        AudioFormat::Flac => parse_flac(reader, file_len)?,
        AudioFormat::Mp3 => parse_mp3(reader, file_len)?,
    };

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(sanitize_tag_string)
        .unwrap_or_else(|| "Track".into());

    let stem_fallback = path
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(sanitize_tag_string)
        .unwrap_or_else(|| file_name.clone());

    let title = fields.title.unwrap_or(stem_fallback);
    let artist = fields.artist.unwrap_or_else(|| "Unknown Artist".into());
    let album = fields.album.unwrap_or_else(|| "Unknown Album".into());
    let format_badge =
        TrackMetadata::compute_format_badge(format, fields.bits_per_sample, fields.bitrate_kbps);

    Ok(TrackMetadata {
        path: path.to_path_buf(),
        file_name,
        format,
        title,
        artist,
        album,
        track_number: fields.track_number,
        year: fields.year,
        sample_rate_hz: fields.sample_rate_hz,
        channels: fields.channels,
        bits_per_sample: fields.bits_per_sample,
        bitrate_kbps: fields.bitrate_kbps,
        duration_ms: fields.duration_ms,
        format_badge,
    })
}

fn read_exact_bounded<R: Read>(r: &mut R, buf: &mut [u8], budget: &mut usize) -> io::Result<bool> {
    if buf.len() > *budget {
        return Ok(false);
    }
    match r.read_exact(buf) {
        Ok(()) => {
            *budget -= buf.len();
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

fn decode_latin1_or_utf8(bytes: &[u8]) -> String {
    let trimmed = match bytes.iter().position(|&b| b == 0) {
        Some(n) => &bytes[..n],
        None => bytes,
    };
    if let Ok(s) = std::str::from_utf8(trimmed) {
        s.to_owned()
    } else {
        trimmed.iter().map(|&b| char::from(b)).collect()
    }
}
