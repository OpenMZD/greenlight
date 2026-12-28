//! Audio-focus arbitration, sink lifecycle logging, and play-order management for [`PlaybackController`].

use super::{
    MAX_HAL_COMMAND_QUEUE, MAX_POLITE_DUCK_DB, MediaError, MediaFocusState, PlaybackController,
    PlaybackState, PumpOutcome, RepeatMode, xorshift64,
};
use crate::pcm::{PcmSourceFactory, ResamplingPcmStage, TARGET_CHANNELS, TARGET_SAMPLE_RATE_HZ};
use crate::sink::AudioOutSink;
use mzd_protocol::{AudioStream, HalCommand};
use std::path::Path;

impl<S: AudioOutSink, F: PcmSourceFactory> PlaybackController<S, F> {
    /// Configure software polite-ducking attenuation (`0..=60` dB) applied strictly to the USB
    /// media PCM buffer (e.g. `-14` dB during turn-by-turn Nav prompts). Never alters hardware DAC.
    pub fn set_polite_duck_db(&mut self, duck_db: u8) {
        let clamped = duck_db.min(MAX_POLITE_DUCK_DB);
        self.duck_db = clamped;
        if self.owns_media_focus() {
            self.focus_state = if clamped > 0 {
                MediaFocusState::Ducked { duck_db: clamped }
            } else {
                MediaFocusState::Owned
            };
        }
    }

    /// Pause USB media cleanly when a transient audio stream (Bluetooth HFP call / voice) preempts.
    pub fn on_transient_focus_lost(&mut self) {
        if self.state == PlaybackState::Playing {
            self.pause_sink_logged("on_transient_focus_lost");
            self.state = PlaybackState::Paused;
            self.resume_after_transient = true;
            self.release_media_focus_if_owned();
            self.focus_state = MediaFocusState::YieldedTransient;
            self.rms.reset();
        } else if self.owns_media_focus() {
            self.release_media_focus_if_owned();
            self.focus_state = MediaFocusState::YieldedTransient;
        }
    }

    /// Resume USB media automatically when a transient interruption ends (only if USB was playing).
    pub fn on_transient_focus_regained(&mut self) -> Result<(), MediaError> {
        if self.focus_state != MediaFocusState::YieldedTransient {
            return Ok(());
        }
        let should_resume = self.resume_after_transient;
        self.resume_after_transient = false;
        self.focus_state = MediaFocusState::Idle;
        if should_resume && !self.library.is_empty() {
            self.play()?;
        }
        Ok(())
    }

    /// Yield `AudioStream::Media` cleanly to CarPlay or Wireless Android Auto.
    ///
    /// Closes the hardware ALSA sink immediately and pauses USB media WITHOUT emitting
    /// `ReleaseFocus(AudioStream::Media)` so the incoming projection session's focus is never killed.
    pub fn yield_to_projection(&mut self) {
        self.resume_after_transient = false;
        self.close_sink_logged("yield_to_projection");
        if self.state == PlaybackState::Playing {
            self.state = PlaybackState::Paused;
        }
        self.rms.reset();
        self.focus_state = MediaFocusState::YieldedToProjection;
    }

    pub(super) fn owns_media_focus(&self) -> bool {
        matches!(
            self.focus_state,
            MediaFocusState::Owned | MediaFocusState::Ducked { .. }
        )
    }

    fn push_hal_cmd(&mut self, cmd: HalCommand) {
        if self.hal_commands.len() >= MAX_HAL_COMMAND_QUEUE {
            self.hal_commands.pop_front();
        }
        self.hal_commands.push_back(cmd);
    }

    pub(super) fn ensure_media_focus(&mut self) {
        if !self.owns_media_focus() {
            self.push_hal_cmd(HalCommand::SetAudioFocus {
                stream: AudioStream::Media,
                active: true,
            });
        }
        self.focus_state = if self.duck_db > 0 {
            MediaFocusState::Ducked {
                duck_db: self.duck_db,
            }
        } else {
            MediaFocusState::Owned
        };
    }

    pub(super) fn release_media_focus_if_owned(&mut self) {
        if self.owns_media_focus() {
            self.push_hal_cmd(HalCommand::SetAudioFocus {
                stream: AudioStream::Media,
                active: false,
            });
            self.focus_state = MediaFocusState::Idle;
        }
    }

    pub(super) fn close_sink_logged(&mut self, context: &str) {
        if let Err(err) = self.sink.close() {
            self.sink_error_count = self.sink_error_count.saturating_add(1);
            let msg = format!("close ({context}): {err}");
            eprintln!("[greenlight-media] sink {msg}");
            self.last_sink_error = Some(msg);
        }
    }

    pub(super) fn pause_sink_logged(&mut self, context: &str) {
        if let Err(err) = self.sink.pause() {
            self.sink_error_count = self.sink_error_count.saturating_add(1);
            let msg = format!("pause ({context}): {err}");
            eprintln!("[greenlight-media] sink {msg}");
            self.last_sink_error = Some(msg);
        }
    }

    pub(super) fn abort_playback_and_release_focus(&mut self) {
        self.resume_after_transient = false;
        self.active_stage = None;
        self.close_sink_logged("abort_playback");
        self.rms.reset();
        self.state = PlaybackState::Stopped;
        if self.focus_state == MediaFocusState::YieldedTransient {
            self.focus_state = MediaFocusState::Idle;
        } else {
            self.release_media_focus_if_owned();
        }
    }

    pub(super) fn open_current_and_start(&mut self) -> Result<(), MediaError> {
        let idx = self.current_track_index().ok_or(MediaError::EmptyLibrary)?;
        let track = self
            .library
            .get(idx)
            .ok_or(MediaError::InvalidTrackIndex(idx))?
            .clone();

        // Fail-closed ordering: open decoder and ALSA sink BEFORE claiming audio focus or Playing.
        let source = match self.factory.open(&track) {
            Ok(s) => s,
            Err(err) => {
                self.abort_playback_and_release_focus();
                return Err(MediaError::Decoder(err));
            }
        };
        let stage = match ResamplingPcmStage::new(source) {
            Ok(st) => st,
            Err(err) => {
                self.abort_playback_and_release_focus();
                return Err(MediaError::Decoder(err));
            }
        };
        if !self.sink.is_open()
            && let Err(err) = self.sink.open(TARGET_SAMPLE_RATE_HZ, TARGET_CHANNELS)
        {
            self.abort_playback_and_release_focus();
            return Err(MediaError::Sink(err));
        }

        self.active_stage = Some(stage);
        self.ensure_media_focus();
        self.state = PlaybackState::Playing;
        Ok(())
    }

    pub(super) fn handle_track_eof(&mut self) -> Result<PumpOutcome, MediaError> {
        match self.compute_next_order_pos(true) {
            Some(next_pos) => {
                self.order_pos = Some(next_pos);
                self.active_stage = None;
                self.open_current_and_start()?;
                Ok(PumpOutcome::TrackEnded {
                    advanced_to: self.current_track_index(),
                })
            }
            None => {
                self.abort_playback_and_release_focus();
                Ok(PumpOutcome::TrackEnded { advanced_to: None })
            }
        }
    }

    pub(super) fn compute_next_order_pos(&self, is_eof: bool) -> Option<usize> {
        let len = self.play_order.len();
        if len == 0 {
            return None;
        }
        let cur = self.order_pos?;
        if is_eof && self.repeat == RepeatMode::One {
            return Some(cur);
        }
        if cur + 1 < len {
            Some(cur + 1)
        } else {
            match self.repeat {
                RepeatMode::All => Some(0),
                RepeatMode::One if !is_eof => Some(0),
                RepeatMode::Off | RepeatMode::One => None,
            }
        }
    }

    pub(super) fn set_order_pos_for_track(&mut self, track_index: usize) {
        if self.play_order.len() != self.library.len() {
            self.rebuild_play_order(Some(track_index));
            return;
        }
        if let Some(pos) = self.play_order.iter().position(|&i| i == track_index) {
            self.order_pos = Some(pos);
        } else {
            self.rebuild_play_order(Some(track_index));
        }
    }

    pub(super) fn rebuild_play_order(&mut self, anchor_track: Option<usize>) {
        let len = self.library.len();
        if len == 0 {
            self.play_order.clear();
            self.order_pos = None;
            return;
        }

        let mut order: Vec<usize> = (0..len).collect();
        if self.shuffle && len > 1 {
            let mut rng = self.shuffle_seed;
            for i in (1..len).rev() {
                let j = (xorshift64(&mut rng) as usize) % (i + 1);
                order.swap(i, j);
            }
            if let Some(anchor) = anchor_track.filter(|&a| a < len)
                && let Some(pos) = order.iter().position(|&i| i == anchor)
            {
                order.swap(0, pos);
            }
        }

        self.play_order = order;
        self.order_pos = match anchor_track.filter(|&a| a < len) {
            Some(anchor) => self.play_order.iter().position(|&i| i == anchor),
            None => Some(0),
        };
    }

    pub(super) fn reconcile_after_library_change(&mut self, active_path: Option<&Path>) {
        if self.library.is_empty() {
            self.abort_playback_and_release_focus();
            self.rebuild_play_order(None);
            return;
        }
        match active_path.and_then(|p| self.library.find_by_path(p)) {
            Some(new_idx) => self.rebuild_play_order(Some(new_idx)),
            None => {
                if self.state != PlaybackState::Stopped {
                    self.abort_playback_and_release_focus();
                }
                self.rebuild_play_order(None);
            }
        }
    }
}
