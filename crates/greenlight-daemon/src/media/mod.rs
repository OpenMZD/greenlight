// SPDX-License-Identifier: GPL-3.0-or-later
//! Native USB Audio Library, Metadata Cache & Real-Time Silk-Wave RMS Player (`#20`, `#35`).
//!
//! Replaces the legacy `aplay <path>` stub with `crates/greenlight-media`:
//! - Zero-brick removable USB scanner (`UsbMountWatcher` + `scan_mount_root`, strictly rejecting
//!   internal CMU flash `/dev/mmcblk*`, `/dev/mtd*`, `/dev/ubi*`, enforcing `O_NOFOLLOW`,
//!   distinct mount boundary, and bounded WAV/FLAC/ID3v2 metadata reads).
//! - Non-blocking background pump thread (`gl-usb-media`) driving `PlaybackController`
//!   (streaming 48 kHz stereo PCM, zero-alloc resampling, software-only Q15 polite ducking,
//!   real-time `SilkRmsAnalyzer` -> Kodo `ExternalAudioRms`, and leak-free `yield_to_projection`
//!   for CarPlay / Android Auto).
//! - Lock-free 60 Hz compositor telemetry (`poll()`, `live_rms()`, `is_playing()`) with zero
//!   disk I/O, zero mutex blocking, and zero heap allocations on the render thread.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod usb_cache;

#[cfg(target_os = "linux")]
pub use usb_cache::refresh_usb_music_cache;
pub use usb_cache::{cached_usb_kodo_snapshot, cached_usb_library_if_newer};

use greenlight_media::metadata::TrackMetadata;
use greenlight_media::pcm::PcmSourceFactory;
use greenlight_media::player::{
    MAX_HAL_COMMAND_QUEUE, MediaFocusState, PlaybackController, PlaybackState, PumpOutcome,
};
use greenlight_media::scanner::ScannerConfig;
use greenlight_media::sink::{AlsaConfig, AlsaPipeSink, AudioOutSink};
use mzd_protocol::HalCommand;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Standard 20 ms chunk pacing (960 stereo frames @ 48 kHz).
const DEFAULT_PUMP_INTERVAL: Duration = Duration::from_millis(20);
/// Hard cap on queued transport commands in the background mailbox.
const MAX_PENDING_MEDIA_CMDS: usize = 64;
/// Sentinel `u32` bit pattern representing `live_rms() == None` (idle / yielded).
const RMS_NONE_SENTINEL: u32 = u32::MAX;

#[derive(Debug)]
enum MediaCmd {
    LoadTracks(Vec<TrackMetadata>),
    PlayIndex(usize),
    Pause,
    Stop,
    TransientFocusLost,
    TransientFocusRegained,
    YieldToProjection,
}

impl MediaCmd {
    fn is_preemption(&self) -> bool {
        matches!(
            self,
            Self::Stop | Self::Pause | Self::TransientFocusLost | Self::YieldToProjection
        )
    }

    fn is_protected(&self) -> bool {
        matches!(self, Self::LoadTracks(_)) || self.is_preemption()
    }
}

struct MediaMailbox {
    queue: VecDeque<MediaCmd>,
    shutdown: bool,
}

impl MediaMailbox {
    fn push(&mut self, cmd: MediaCmd) {
        if self.shutdown {
            return;
        }
        if cmd.is_preemption() {
            // High-priority stop/pause/yield supersedes stale pending transport requests
            // and can never be dropped even under a rapid knob burst.
            self.queue
                .retain(|pending| matches!(pending, MediaCmd::LoadTracks(_)));
            self.queue.push_back(cmd);
            return;
        }
        if matches!(cmd, MediaCmd::LoadTracks(_)) {
            // Newer library snapshots supersede older queued LoadTracks commands so hot-plug
            // bursts cannot fill the queue or evict pending preemption commands.
            self.queue
                .retain(|pending| !matches!(pending, MediaCmd::LoadTracks(_)));
            if self.queue.len() >= MAX_PENDING_MEDIA_CMDS {
                if let Some(pos) = self.queue.iter().position(|p| !p.is_protected()) {
                    self.queue.remove(pos);
                } else {
                    self.queue.pop_front();
                }
            }
            self.queue.push_back(cmd);
            return;
        }
        if self.queue.len() >= MAX_PENDING_MEDIA_CMDS {
            // Evict only the oldest non-protected transport command so queued LoadTracks
            // or preemption commands are never silently lost under a rapid knob burst.
            if let Some(pos) = self.queue.iter().position(|p| !p.is_protected()) {
                self.queue.remove(pos);
            } else {
                return;
            }
        }
        self.queue.push_back(cmd);
    }
}

struct SharedPlayerState {
    playing: AtomicBool,
    progress_bits: AtomicU32,
    rms_bits: AtomicU32,
    duck_db: AtomicU8,
    hal_outbox: Mutex<VecDeque<HalCommand>>,
}

impl SharedPlayerState {
    fn new() -> Self {
        Self {
            playing: AtomicBool::new(false),
            progress_bits: AtomicU32::new(0.0_f32.to_bits()),
            rms_bits: AtomicU32::new(RMS_NONE_SENTINEL),
            duck_db: AtomicU8::new(0),
            hal_outbox: Mutex::new(VecDeque::with_capacity(16)),
        }
    }

    fn publish<S: AudioOutSink, F: PcmSourceFactory>(&self, ctrl: &mut PlaybackController<S, F>) {
        let snap = ctrl.snapshot();
        let is_playing = snap.state == PlaybackState::Playing;
        self.playing.store(is_playing, Ordering::Release);
        self.progress_bits
            .store(snap.progress.clamp(0.0, 1.0).to_bits(), Ordering::Release);
        let rms_encoded = match snap.rms_level {
            Some(r) if r.is_finite() => r.clamp(0.0, 1.0).to_bits(),
            _ => RMS_NONE_SENTINEL,
        };
        self.rms_bits.store(rms_encoded, Ordering::Release);

        let cmds = ctrl.drain_hal_commands();
        if !cmds.is_empty()
            && let Ok(mut out) = self.hal_outbox.lock()
        {
            for cmd in cmds {
                if out.len() >= MAX_HAL_COMMAND_QUEUE {
                    out.pop_front();
                }
                out.push_back(cmd);
            }
        }
    }
}

/// Non-blocking native USB Audio player backed by `crates/greenlight-media`.
///
/// All USB file reads, PCM decoding/resampling, Q15 software ducking, `SilkRmsAnalyzer` RMS
/// metering, and ALSA `aplay` streaming run on a dedicated `gl-usb-media` background thread so
/// the 60 Hz DRM/KMS compositor loop never blocks on storage or ALSA I/O.
pub struct UsbAudioPlayer {
    mailbox: Arc<(Mutex<MediaMailbox>, Condvar)>,
    shared: Arc<SharedPlayerState>,
    worker: Option<JoinHandle<()>>,
}

impl UsbAudioPlayer {
    /// Spawn the production Mazda Gen-1 USB audio player (`AlsaPipeSink` on `hw:0,0` +
    /// zero-brick `BuiltinWavDecoder` enforcing `ScannerConfig::mazda_default()`).
    pub fn new() -> Self {
        let sink = AlsaPipeSink::new(AlsaConfig::mazda_tlv320())
            .expect("static AlsaConfig::mazda_tlv320 is valid");
        let ctrl =
            PlaybackController::with_builtin_wav_config(sink, ScannerConfig::mazda_default());
        Self::with_controller(ctrl, DEFAULT_PUMP_INTERVAL)
    }

    /// Spawn a player around any `PlaybackController<S, F>` (used by deterministic unit tests
    /// with `MockAudioSink` + `StaticPcmSource` / `BuiltinWavDecoder`).
    pub fn with_controller<S, F>(ctrl: PlaybackController<S, F>, pump_interval: Duration) -> Self
    where
        S: AudioOutSink + 'static,
        F: PcmSourceFactory + 'static,
    {
        let mailbox = Arc::new((
            Mutex::new(MediaMailbox {
                queue: VecDeque::with_capacity(16),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let shared = Arc::new(SharedPlayerState::new());

        let mb_bg = Arc::clone(&mailbox);
        let sh_bg = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("gl-usb-media".to_string())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                unsafe {
                    let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 0);
                }
                run_media_worker(ctrl, pump_interval, mb_bg, sh_bg);
            })
            .ok();

        Self {
            mailbox,
            shared,
            worker,
        }
    }

    fn enqueue(&self, cmd: MediaCmd) {
        let (lock, cvar) = &*self.mailbox;
        if let Ok(mut mb) = lock.lock() {
            if mb.shutdown {
                return;
            }
            mb.push(cmd);
            cvar.notify_one();
        }
    }

    /// Replace the player's track library (called automatically when `UsbMountWatcher` detects
    /// a newly mounted or unmounted USB drive).
    pub fn load_tracks(&self, tracks: Vec<TrackMetadata>) {
        self.enqueue(MediaCmd::LoadTracks(tracks));
    }

    /// Start or resume playback of track `index` in the current library.
    pub fn play_index(&self, index: usize) {
        self.enqueue(MediaCmd::PlayIndex(index));
    }

    /// Pause playback while retaining exact millisecond track position and smoothly decaying
    /// the Kodo Silk-Wave RMS meter to silence.
    pub fn pause(&self) {
        self.enqueue(MediaCmd::Pause);
    }

    /// Stop playback completely and release `AudioStream::Media` focus.
    pub fn stop(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared
            .rms_bits
            .store(RMS_NONE_SENTINEL, Ordering::Release);
        self.enqueue(MediaCmd::Stop);
    }

    /// Configure software-only polite ducking attenuation (`0..=60` dB) applied strictly to USB
    /// PCM frames (never modifies TLV320 master hardware volume). Lock-free & coalesced.
    #[allow(dead_code)]
    pub fn set_polite_duck_db(&self, duck_db: u8) {
        self.shared.duck_db.store(duck_db, Ordering::Release);
        let (_, cvar) = &*self.mailbox;
        cvar.notify_one();
    }

    /// Pause USB playback cleanly when a transient interruption (HFP call / Siri) arrives,
    /// marking it for automatic resume once the transient stream ends.
    pub fn on_transient_focus_lost(&self) {
        self.shared.playing.store(false, Ordering::Release);
        self.enqueue(MediaCmd::TransientFocusLost);
    }

    /// Automatically resume USB playback after a transient HFP call / Siri interruption ends.
    pub fn on_transient_focus_regained(&self) {
        self.enqueue(MediaCmd::TransientFocusRegained);
    }

    /// Yield `AudioStream::Media` cleanly to CarPlay or Wireless Android Auto without emitting
    /// `ReleaseFocus(AudioStream::Media)` (so incoming projection audio focus is never killed!).
    pub fn yield_to_projection(&self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared
            .rms_bits
            .store(RMS_NONE_SENTINEL, Ordering::Release);
        self.enqueue(MediaCmd::YieldToProjection);
    }

    /// Lock-free playing indicator (O(1), safe on 60 Hz render loop).
    #[inline]
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    /// Lock-free live smoothed Silk-Wave RMS envelope (`0.0..=1.0`), or `None` when idle/yielded.
    /// Feed directly into `KodoInput::ExternalAudioRms`.
    #[inline]
    pub fn live_rms(&self) -> Option<f32> {
        let bits = self.shared.rms_bits.load(Ordering::Acquire);
        if bits == RMS_NONE_SENTINEL {
            None
        } else {
            let v = f32::from_bits(bits);
            if v.is_finite() {
                Some(v.clamp(0.0, 1.0))
            } else {
                None
            }
        }
    }

    /// Lock-free `(is_playing, progress_0_to_1)` snapshot for the 60 Hz compositor loop.
    #[inline]
    pub fn poll(&mut self) -> (bool, f32) {
        let playing = self.is_playing();
        let prog = f32::from_bits(self.shared.progress_bits.load(Ordering::Acquire));
        (
            playing,
            if prog.is_finite() {
                prog.clamp(0.0, 1.0)
            } else {
                0.0
            },
        )
    }

    /// Drain pending `mzd_protocol::HalCommand` focus commands emitted by `PlaybackController`.
    pub fn drain_hal_commands(&self) -> Vec<HalCommand> {
        self.shared
            .hal_outbox
            .try_lock()
            .ok()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }
}

impl Default for UsbAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for UsbAudioPlayer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.mailbox;
        if let Ok(mut mb) = lock.lock() {
            mb.shutdown = true;
            mb.queue.clear();
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn handle_media_cmd<S: AudioOutSink, F: PcmSourceFactory>(
    ctrl: &mut PlaybackController<S, F>,
    cmd: MediaCmd,
) {
    match cmd {
        MediaCmd::LoadTracks(tracks) => {
            ctrl.load_tracks(tracks);
        }
        MediaCmd::PlayIndex(idx) => {
            let same_paused = ctrl.current_track_index() == Some(idx)
                && ctrl.state() == PlaybackState::Paused
                && ctrl.focus_state() != MediaFocusState::YieldedToProjection;
            let res = if same_paused {
                ctrl.play()
            } else {
                ctrl.select_track(idx, true)
            };
            if let Err(err) = res {
                gl_warn!("GREENLIGHT_MEDIA_PLAY_ERR(idx={idx}): {err}");
            } else if let Some(track) = ctrl.snapshot().track {
                gl_log!(
                    "GREENLIGHT_AUDIO_PLAY: {} ({:.1}s, {})",
                    track.path.display(),
                    track.duration_ms as f32 / 1000.0,
                    track.format_badge
                );
            }
        }
        MediaCmd::Pause => {
            ctrl.pause();
        }
        MediaCmd::Stop => {
            ctrl.stop();
        }
        MediaCmd::TransientFocusLost => {
            ctrl.on_transient_focus_lost();
        }
        MediaCmd::TransientFocusRegained => {
            if let Err(err) = ctrl.on_transient_focus_regained() {
                gl_warn!("GREENLIGHT_MEDIA_REGAIN_ERR: {err}");
            }
        }
        MediaCmd::YieldToProjection => {
            ctrl.yield_to_projection();
        }
    }
}

fn run_media_worker<S: AudioOutSink, F: PcmSourceFactory>(
    mut ctrl: PlaybackController<S, F>,
    pump_interval: Duration,
    mailbox: Arc<(Mutex<MediaMailbox>, Condvar)>,
    shared: Arc<SharedPlayerState>,
) {
    let mut next_deadline = Instant::now();
    loop {
        // 1. Apply any lock-free software polite ducking update
        let desired_duck = shared.duck_db.load(Ordering::Acquire);
        if ctrl.duck_db() != desired_duck {
            ctrl.set_polite_duck_db(desired_duck);
        }

        // 2. Drain all pending transport commands immediately
        let mut drained = Vec::new();
        {
            let (lock, _) = &*mailbox;
            let Ok(mut mb) = lock.lock() else {
                break;
            };
            if mb.shutdown {
                break;
            }
            drained.extend(mb.queue.drain(..));
        }
        for cmd in drained {
            handle_media_cmd(&mut ctrl, cmd);
            next_deadline = Instant::now();
        }

        // 3. Pump one 20 ms 48 kHz stereo chunk (or smooth RMS decay when paused)
        let active_work = match ctrl.pump_chunk() {
            Ok(
                PumpOutcome::Rendered { .. }
                | PumpOutcome::TrackEnded {
                    advanced_to: Some(_),
                }
                | PumpOutcome::Silent { rms_level: Some(_) },
            ) => true,
            Ok(
                PumpOutcome::Silent { rms_level: None }
                | PumpOutcome::TrackEnded { advanced_to: None },
            ) => false,
            Err(err) => {
                gl_warn!("GREENLIGHT_MEDIA_PUMP_ERR: {err}");
                false
            }
        };

        shared.publish(&mut ctrl);

        // 4. Pace next chunk or park on Condvar with 0% CPU until the next command arrives
        let (lock, cvar) = &*mailbox;
        let Ok(mut mb) = lock.lock() else {
            break;
        };
        if mb.shutdown {
            break;
        }
        if !mb.queue.is_empty() {
            continue;
        }
        if !active_work {
            let Ok(guard) = cvar.wait(mb) else {
                break;
            };
            mb = guard;
            if mb.shutdown {
                break;
            }
            next_deadline = Instant::now();
        } else if !pump_interval.is_zero() {
            next_deadline += pump_interval;
            let now = Instant::now();
            if now < next_deadline {
                let wait_dur = next_deadline - now;
                let _ = cvar.wait_timeout(mb, wait_dur);
            } else {
                // ALSA backpressure already paced us; realign deadline to prevent catch-up burst.
                next_deadline = now;
            }
        }
    }

    // Ensure sink is cleanly closed & reaped before thread exits
    ctrl.stop();
    shared.publish(&mut ctrl);
}

#[cfg(test)]
mod tests;
