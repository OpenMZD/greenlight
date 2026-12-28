//! Playback state enums, snapshots, error types, and multi-mount [`MediaLibrary`].

use crate::metadata::TrackMetadata;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Pressing Previous when elapsed position exceeds 3 seconds restarts the active track.
pub const SMART_PREV_RESTART_MS: u64 = 3_000;
/// Bounded queue depth for emitted HAL audio focus commands.
pub const MAX_HAL_COMMAND_QUEUE: usize = 64;
/// Maximum software polite-ducking attenuation (60 dB = silence).
pub const MAX_POLITE_DUCK_DB: u8 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaFocusState {
    /// USB media does not hold `AudioStream::Media` focus.
    Idle,
    /// USB media actively owns `AudioStream::Media` at full level.
    Owned,
    /// USB media owns `AudioStream::Media` while politely ducked in software (Nav/Alerts active).
    Ducked { duck_db: u8 },
    /// USB media paused temporarily for a transient stream (e.g. HFP phone call) and may resume.
    YieldedTransient,
    /// USB media yielded `AudioStream::Media` to a projection provider (CarPlay / Android Auto).
    YieldedToProjection,
}

/// Result of pumping one 20 ms audio chunk through the pipeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PumpOutcome {
    /// Controller is stopped, paused, or yielded; no PCM written to hardware sink.
    Silent { rms_level: Option<f32> },
    /// One 48 kHz stereo PCM chunk was decoded, optionally ducked, analyzed, and written to sink.
    Rendered {
        frames_written: usize,
        rms_level: f32,
        position_ms: u64,
    },
    /// Current track reached EOF; reports the newly active track index if auto-advanced.
    TrackEnded { advanced_to: Option<usize> },
}

#[derive(Debug)]
pub enum MediaError {
    EmptyLibrary,
    InvalidTrackIndex(usize),
    Decoder(io::Error),
    Sink(io::Error),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyLibrary => write!(f, "USB media library is empty"),
            Self::InvalidTrackIndex(i) => write!(f, "track index {i} out of bounds"),
            Self::Decoder(e) => write!(f, "audio decoder error: {e}"),
            Self::Sink(e) => write!(f, "ALSA audio sink error: {e}"),
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decoder(e) | Self::Sink(e) => Some(e),
            Self::EmptyLibrary | Self::InvalidTrackIndex(_) => None,
        }
    }
}

/// UI-ready immutable snapshot of playback state & smoothed silk-wave RMS level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSnapshot {
    pub state: PlaybackState,
    pub focus_state: MediaFocusState,
    pub track_index: Option<usize>,
    pub track: Option<TrackMetadata>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub progress: f32,
    /// Finite `0.0..=1.0` envelope for `KodoInput::ExternalAudioRms`, or `None` when inactive.
    pub rms_level: Option<f32>,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub duck_db: u8,
    pub library_len: usize,
}

/// Multi-mount USB audio track library with deterministic ordering.
#[derive(Debug, Clone, Default)]
pub struct MediaLibrary {
    mounts: BTreeMap<PathBuf, Vec<TrackMetadata>>,
    flat: Vec<TrackMetadata>,
}

impl MediaLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace all tracks indexed for a specific removable USB mount root.
    pub fn upsert_mount(&mut self, mount_root: PathBuf, tracks: Vec<TrackMetadata>) {
        self.mounts.insert(mount_root, tracks);
        self.rebuild_flat();
    }

    /// Remove all tracks belonging to an unmounted USB root. Returns `true` if any existed.
    pub fn remove_mount(&mut self, mount_root: &Path) -> bool {
        let removed = self.mounts.remove(mount_root).is_some();
        if removed {
            self.rebuild_flat();
        }
        removed
    }

    /// Replace the entire library with a flat track list (convenience for single-USB / tests).
    pub fn set_tracks(&mut self, tracks: Vec<TrackMetadata>) {
        self.mounts.clear();
        if !tracks.is_empty() {
            self.mounts.insert(PathBuf::from("/mnt/usb"), tracks);
        }
        self.rebuild_flat();
    }

    pub fn clear(&mut self) {
        self.mounts.clear();
        self.flat.clear();
    }

    pub fn tracks(&self) -> &[TrackMetadata] {
        &self.flat
    }

    pub fn len(&self) -> usize {
        self.flat.len()
    }

    pub fn is_empty(&self) -> bool {
        self.flat.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&TrackMetadata> {
        self.flat.get(index)
    }

    pub fn find_by_path(&self, path: &Path) -> Option<usize> {
        self.flat.iter().position(|t| t.path == path)
    }

    fn rebuild_flat(&mut self) {
        self.flat.clear();
        for tracks in self.mounts.values() {
            self.flat.extend(tracks.iter().cloned());
        }
        self.flat.sort_by(|a, b| {
            a.album
                .to_ascii_lowercase()
                .cmp(&b.album.to_ascii_lowercase())
                .then_with(|| {
                    a.track_number
                        .unwrap_or(u16::MAX)
                        .cmp(&b.track_number.unwrap_or(u16::MAX))
                })
                .then_with(|| {
                    a.title
                        .to_ascii_lowercase()
                        .cmp(&b.title.to_ascii_lowercase())
                })
                .then_with(|| {
                    a.file_name
                        .to_ascii_lowercase()
                        .cmp(&b.file_name.to_ascii_lowercase())
                })
                .then_with(|| a.path.cmp(&b.path))
        });
    }
}

/// Deterministic xorshift64 PRNG for zero-dependency repeatable Fisher-Yates shuffle.
pub(super) fn xorshift64(state: &mut u64) -> u64 {
    let mut x = if *state == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        *state
    };
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}
