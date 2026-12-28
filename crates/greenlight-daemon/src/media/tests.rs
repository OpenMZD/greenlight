// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for non-blocking USB audio player, mailbox eviction, and WAV scanning.

use super::*;
use greenlight_media::metadata::AudioFormat;
use greenlight_media::pcm::{PcmSource, StaticPcmSource};
use greenlight_media::player::MediaLibrary;
use greenlight_media::rms::RmsConfig;
use greenlight_media::scanner::scan_mount_root;
use greenlight_media::sink::MockAudioSink;
use mzd_protocol::{AudioStream, HalCommand};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

static MEDIA_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct SineTrackFactory;

impl PcmSourceFactory for SineTrackFactory {
    fn open(&self, track: &TrackMetadata) -> io::Result<Box<dyn PcmSource>> {
        let freq = if track.title.contains("Two") {
            880.0
        } else {
            440.0
        };
        Ok(Box::new(StaticPcmSource::sine(
            48_000,
            track.duration_ms.max(2_000),
            freq,
            0.75,
        )))
    }
}

fn make_track(idx: usize, title: &str, duration_ms: u64) -> TrackMetadata {
    TrackMetadata {
        path: PathBuf::from(format!("/mnt/usb/0{idx}_{title}.wav")),
        file_name: format!("0{idx}_{title}.wav"),
        format: AudioFormat::Wav,
        title: title.into(),
        artist: "Test Artist".into(),
        album: "Test Album".into(),
        track_number: Some(idx as u16),
        year: Some(2026),
        sample_rate_hz: 48_000,
        channels: 2,
        bits_per_sample: 16,
        bitrate_kbps: Some(1536),
        duration_ms,
        format_badge: "16-BIT · WAV".into(),
    }
}

fn wait_until(timeout_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        thread::sleep(Duration::from_millis(2));
    }
    cond()
}

fn write_minimal_wav(path: &Path, frames: usize) {
    let sample_rate = 48_000u32;
    let channels = 2u16;
    let bits = 16u16;
    let data_bytes = (frames * usize::from(channels) * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let s = ((i as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 20_000.0) as i16;
        out.extend_from_slice(&s.to_le_bytes());
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

#[test]
fn usb_player_streams_pcm_emits_live_silk_rms_and_yields_cleanly_to_carplay() {
    let ctrl = PlaybackController::new(
        MockAudioSink::default(),
        SineTrackFactory,
        RmsConfig::default(),
    );
    let mut player = UsbAudioPlayer::with_controller(ctrl, Duration::from_millis(2));
    player.load_tracks(vec![
        make_track(1, "Track One", 20_000),
        make_track(2, "Track Two", 20_000),
    ]);
    player.play_index(0);

    assert!(
        wait_until(500, || player.is_playing()
            && player.live_rms().is_some_and(|r| r > 0.1 && r <= 1.0)),
        "expected live playback and Silk-Wave RMS > 0.1"
    );
    let (playing, _prog) = player.poll();
    assert!(playing);

    // Drain initial RequestFocus(Media) command
    let initial_cmds = player.drain_hal_commands();
    assert!(initial_cmds.contains(&HalCommand::SetAudioFocus {
        stream: AudioStream::Media,
        active: true,
    }));

    // Switch tracks via production play_index() and apply software polite ducking
    player.play_index(1);
    player.set_polite_duck_db(12);
    assert!(wait_until(500, || player.is_playing()
        && player.live_rms().is_some_and(|r| r > 0.01 && r <= 1.0)));

    // Yield cleanly to CarPlay -> pauses playback, clears RMS, NEVER emits ReleaseFocus(Media)!
    player.drain_hal_commands();
    player.yield_to_projection();
    assert!(wait_until(500, || !player.is_playing() && player.live_rms().is_none()));
    thread::sleep(Duration::from_millis(20));
    let post_yield_cmds = player.drain_hal_commands();
    assert!(
        !post_yield_cmds.contains(&HalCommand::SetAudioFocus {
            stream: AudioStream::Media,
            active: false,
        }),
        "yield_to_projection must never kill CarPlay focus: {post_yield_cmds:?}"
    );
}

#[test]
fn transient_focus_pause_and_resume_preserves_exact_track_position() {
    let ctrl = PlaybackController::new(
        MockAudioSink::default(),
        SineTrackFactory,
        RmsConfig::default(),
    );
    let mut player = UsbAudioPlayer::with_controller(ctrl, Duration::from_millis(2));
    player.load_tracks(vec![make_track(1, "Roadtrip", 2_000)]);
    player.play_index(0);
    assert!(wait_until(500, || {
        let (playing, prog) = player.poll();
        playing && prog >= 0.35
    }));

    // HFP call / Siri interrupts -> pauses cleanly
    player.on_transient_focus_lost();
    assert!(wait_until(500, || !player.is_playing()));
    let (_, paused_prog) = player.poll();
    assert!(
        paused_prog >= 0.35,
        "paused progress must be preserved: {paused_prog}"
    );

    // Call ends -> resumes automatically from preserved position (immediate check rules out reset-to-0!)
    player.on_transient_focus_regained();
    assert!(wait_until(500, || player.is_playing()));
    let (_, resumed_prog) = player.poll();
    assert!(
        resumed_prog >= paused_prog,
        "resumed progress must not reset to 0: resumed={resumed_prog}, paused={paused_prog}"
    );
    assert!(wait_until(500, || {
        let (playing, prog) = player.poll();
        playing && prog > resumed_prog
    }));
}

#[test]
fn real_wav_scanner_and_builtin_decoder_play_safely_and_reject_symlinks() {
    let seq = MEDIA_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("gl_daemon_media_test_{}_{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let wav_path = root.join("01_test_tone.wav");
    write_minimal_wav(&wav_path, 48_000); // 1.0 s 48 kHz stereo 440 Hz tone
    #[cfg(unix)]
    {
        let link_path = root.join("02_evil_link.wav");
        std::os::unix::fs::symlink(&wav_path, &link_path).unwrap();
    }

    let cfg = ScannerConfig::for_test_root(&root);
    let mut lib = MediaLibrary::new();
    if let Ok(report) = scan_mount_root(&root, &cfg) {
        lib.upsert_mount(root.clone(), report.tracks);
    }
    let tracks = lib.tracks().to_vec();
    assert_eq!(
        tracks.len(),
        1,
        "symlink must be rejected; only real WAV indexed"
    );
    assert_eq!(tracks[0].format, AudioFormat::Wav);
    assert_eq!(tracks[0].sample_rate_hz, 48_000);

    let ctrl = PlaybackController::with_builtin_wav_config(MockAudioSink::default(), cfg);
    let mut player = UsbAudioPlayer::with_controller(ctrl, Duration::from_millis(2));
    player.load_tracks(tracks);
    player.play_index(0);

    assert!(
        wait_until(500, || player.is_playing()
            && player.live_rms().is_some_and(|r| r > 0.05)),
        "real WAV file must decode via BuiltinWavDecoder and emit Silk-Wave RMS"
    );
    player.stop();
    assert!(wait_until(500, || !player.is_playing()));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn mailbox_eviction_preserves_load_tracks_and_preemption_under_transport_burst() {
    let mut mb = MediaMailbox {
        queue: VecDeque::with_capacity(MAX_PENDING_MEDIA_CMDS),
        shutdown: false,
    };
    mb.push(MediaCmd::LoadTracks(vec![make_track(1, "Alpha", 10_000)]));
    mb.push(MediaCmd::YieldToProjection);

    // Flood with more than MAX_PENDING_MEDIA_CMDS transport commands before worker wakes
    for i in 0..(MAX_PENDING_MEDIA_CMDS + 40) {
        mb.push(MediaCmd::PlayIndex(i));
    }

    assert_eq!(mb.queue.len(), MAX_PENDING_MEDIA_CMDS);
    assert!(
        matches!(mb.queue.front(), Some(MediaCmd::LoadTracks(v)) if v.len() == 1 && v[0].title == "Alpha"),
        "LoadTracks must never be evicted by transport bursts"
    );
    assert!(
        matches!(mb.queue.get(1), Some(MediaCmd::YieldToProjection)),
        "queued preemption must never be evicted by transport bursts"
    );
    // Most recent PlayIndex is retained at the tail
    assert!(matches!(
        mb.queue.back(),
        Some(MediaCmd::PlayIndex(idx)) if *idx == MAX_PENDING_MEDIA_CMDS + 39
    ));

    // A newer LoadTracks coalesces the stale one while keeping YieldToProjection intact
    mb.push(MediaCmd::LoadTracks(vec![make_track(2, "Beta", 12_000)]));
    assert_eq!(mb.queue.len(), MAX_PENDING_MEDIA_CMDS);
    assert_eq!(
        mb.queue
            .iter()
            .filter(|c| matches!(c, MediaCmd::LoadTracks(_)))
            .count(),
        1
    );
    assert!(
        mb.queue
            .iter()
            .any(|c| matches!(c, MediaCmd::YieldToProjection))
    );
    assert!(matches!(
        mb.queue.back(),
        Some(MediaCmd::LoadTracks(v)) if v.len() == 1 && v[0].title == "Beta"
    ));

    // Stop preemption clears stale transport/prior preemptions while preserving latest LoadTracks
    mb.push(MediaCmd::Stop);
    assert_eq!(mb.queue.len(), 2);
    assert!(matches!(mb.queue.front(), Some(MediaCmd::LoadTracks(_))));
    assert!(matches!(mb.queue.back(), Some(MediaCmd::Stop)));
}
