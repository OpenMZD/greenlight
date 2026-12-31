// SPDX-License-Identifier: GPL-3.0-or-later
//! Owned CarPlay audio focus, ACC speaker readiness (`SetAudioOutputReady`), Bose L/R nav split
//! (`SetNavSplit` with 80 ms HUD release tail), and Mazda software Nav gain (`SetNavGain`).

use super::buttons::DaemonDirective;
use greenlight_carplay::{ContinuityCommand, MAX_NAV_GAIN_DB, MIN_NAV_GAIN_DB};
use mzd_protocol::{AudioStream as MzdAudioStream, HalCommand};

pub const DEFAULT_NAV_MAZDA_STEP: u8 = 28;
const BOSE_NAV_SPLIT_HOLD_TAIL_MS: u64 = 80;

pub fn mazda_nav_step_to_gain_db(step: u8, max_volume: u8) -> f32 {
    let max_v = max_volume.max(28);
    let s = step.clamp(4, max_v);
    let raw = if s < DEFAULT_NAV_MAZDA_STEP {
        -f32::from(DEFAULT_NAV_MAZDA_STEP - s)
    } else if s > DEFAULT_NAV_MAZDA_STEP {
        let span = f32::from(max_v - DEFAULT_NAV_MAZDA_STEP);
        (f32::from(s - DEFAULT_NAV_MAZDA_STEP) * (MAX_NAV_GAIN_DB / span) * 10.0).round() / 10.0
    } else {
        0.0
    };
    raw.clamp(MIN_NAV_GAIN_DB, MAX_NAV_GAIN_DB)
}

/// Exclusive state for Kodo's Nav Volume HUD hold + 80 ms Bose Ch-0 LEFT release tail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum NavSplitHoldState {
    #[default]
    Inactive,
    /// Kodo Volume HUD is open and latched on `Nav`.
    HudActive,
    /// HUD closed on Bose; holding Ch-0 LEFT split until `deadline_ms` so Bose drops `0x0187`
    /// BEFORE `cprxd` crossfades Music back onto Ch-0 LEFT.
    ReleaseTailUntil(u64),
}

impl NavSplitHoldState {
    const fn is_holding(self) -> bool {
        !matches!(self, Self::Inactive)
    }
}

/// Mutually exclusive `Voice` / `Call` HAL audio focus asserted to `mzdd`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum VoiceOrCallFocus {
    #[default]
    None,
    Voice,
    Call,
}

impl VoiceOrCallFocus {
    const fn stream(self) -> Option<MzdAudioStream> {
        match self {
            Self::None => None,
            Self::Voice => Some(MzdAudioStream::Voice),
            Self::Call => Some(MzdAudioStream::Call),
        }
    }
}

/// Active Layer-1 HAL audio focus state mirrored to `mzdd`.
#[derive(Debug, Default)]
struct CarPlayAudioFocus {
    voice_or_call: VoiceOrCallFocus,
    alt_audio_active: bool,
}

/// Owned controller for CarPlay audio output readiness, Bose/non-Bose Nav gain & split,
/// and HAL stream focus edges.
pub(super) struct AudioNavController {
    focus: CarPlayAudioFocus,
    /// True on Bose-amplified Mazdas where the hardware Bose amp already owns `nav_vol`
    /// (so `cprxd` software Nav gain MUST remain at unity `0.0 dB` to prevent clipping).
    bose_amp_present: bool,
    /// Current ACC / speaker audio-output readiness synced to `cprxd` (`SetAudioOutputReady`),
    /// `false` during Door-Open Stealth Pre-Wake / ACC-OFF / no-TAU bench and `true` once speakers wake.
    audio_output_ready: bool,
    /// Current head-unit entertainment mute state synced to `cprxd` (`SetMediaMuted`).
    media_muted: bool,
    last_nav_vol_step: Option<(u8, u8)>,
    last_sent_nav_gain_db: Option<f32>,
    nav_hold: NavSplitHoldState,
    last_sent_nav_split: Option<(bool, bool)>,
    last_sent_audio_output_ready: Option<bool>,
    last_sent_media_muted: Option<bool>,
}

impl Default for AudioNavController {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioNavController {
    pub(super) fn new() -> Self {
        Self {
            focus: CarPlayAudioFocus::default(),
            bose_amp_present: false,
            audio_output_ready: true,
            media_muted: false,
            last_nav_vol_step: None,
            last_sent_nav_gain_db: None,
            nav_hold: NavSplitHoldState::Inactive,
            last_sent_nav_split: None,
            last_sent_audio_output_ready: None,
            last_sent_media_muted: None,
        }
    }

    pub(super) const fn is_audio_output_ready(&self) -> bool {
        self.audio_output_ready
    }

    pub(super) const fn is_media_muted(&self) -> bool {
        self.media_muted
    }

    pub(super) const fn can_switch_main_audio(&self) -> bool {
        self.audio_output_ready
            && matches!(self.focus.voice_or_call, VoiceOrCallFocus::None)
            && !self.focus.alt_audio_active
    }

    pub(super) const fn is_call_active(&self) -> bool {
        matches!(self.focus.voice_or_call, VoiceOrCallFocus::Call)
    }

    fn emit_audio_output_ready_if_changed(
        &mut self,
        ready: bool,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        if !continuity_connected {
            return None;
        }
        if self.last_sent_audio_output_ready != Some(ready) {
            self.last_sent_audio_output_ready = Some(ready);
            gl_log!("CARPLAY_AUDIO_OUTPUT_READY_TX: ready={ready}");
            return Some(ContinuityCommand::SetAudioOutputReady { ready });
        }
        None
    }

    pub(super) fn set_audio_output_ready(
        &mut self,
        ready: bool,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        self.audio_output_ready = ready;
        self.emit_audio_output_ready_if_changed(ready, continuity_connected)
    }

    fn emit_media_muted_if_changed(
        &mut self,
        muted: bool,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        if !continuity_connected {
            return None;
        }
        if self.last_sent_media_muted != Some(muted) {
            self.last_sent_media_muted = Some(muted);
            gl_log!("CARPLAY_MEDIA_MUTED_TX: muted={muted}");
            return Some(ContinuityCommand::SetMediaMuted { muted });
        }
        None
    }

    pub(super) fn set_media_muted(
        &mut self,
        muted: bool,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        self.media_muted = muted;
        self.emit_media_muted_if_changed(muted, continuity_connected)
    }

    fn emit_nav_gain_if_changed(
        &mut self,
        target_db: f32,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        if !continuity_connected {
            return None;
        }
        let changed = self
            .last_sent_nav_gain_db
            .is_none_or(|prev| (prev - target_db).abs() > 0.01);
        if changed {
            self.last_sent_nav_gain_db = Some(target_db);
            return Some(ContinuityCommand::SetNavGain { gain_db: target_db });
        }
        None
    }

    fn emit_nav_split_if_changed(
        &mut self,
        enabled: bool,
        hold: bool,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        if !continuity_connected {
            return None;
        }
        let pair = (enabled, enabled && hold);
        if self.last_sent_nav_split != Some(pair) && (pair.0 || self.last_sent_nav_split.is_some())
        {
            self.last_sent_nav_split = Some(pair);
            return Some(ContinuityCommand::SetNavSplit {
                enabled: pair.0,
                hold: pair.1,
            });
        }
        None
    }

    fn sync_nav_split(
        &mut self,
        now_ms: u64,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        if !self.bose_amp_present {
            if matches!(self.nav_hold, NavSplitHoldState::ReleaseTailUntil(_)) {
                self.nav_hold = NavSplitHoldState::Inactive;
            }
            return self.emit_nav_split_if_changed(false, false, continuity_connected);
        }
        if let NavSplitHoldState::ReleaseTailUntil(dl) = self.nav_hold
            && now_ms >= dl
        {
            self.nav_hold = NavSplitHoldState::Inactive;
        }
        let hold = self.nav_hold.is_holding();
        self.emit_nav_split_if_changed(true, hold, continuity_connected)
    }

    pub(super) fn on_bose_amp_changed(
        &mut self,
        bose_amp: bool,
        now_ms: u64,
        continuity_connected: bool,
        mut push_continuity: impl FnMut(ContinuityCommand),
    ) {
        self.bose_amp_present = bose_amp;
        if bose_amp {
            let needs_unity_reset = self
                .last_sent_nav_gain_db
                .is_some_and(|prev| prev.abs() > 0.01)
                || (continuity_connected && self.last_sent_nav_gain_db.is_none());
            if needs_unity_reset
                && let Some(cmd) = self.emit_nav_gain_if_changed(0.0, continuity_connected)
            {
                push_continuity(cmd);
            }
        } else if let Some((level, max_level)) = self.last_nav_vol_step {
            let gain_db = mazda_nav_step_to_gain_db(level, max_level);
            if let Some(cmd) = self.emit_nav_gain_if_changed(gain_db, continuity_connected) {
                push_continuity(cmd);
            }
        }
        if let Some(cmd) = self.sync_nav_split(now_ms, continuity_connected) {
            push_continuity(cmd);
        }
    }

    pub(super) fn sync_nav_hud_hold(
        &mut self,
        nav_hud_hold_active: bool,
        now_ms: u64,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        if nav_hud_hold_active {
            self.nav_hold = NavSplitHoldState::HudActive;
        } else if matches!(self.nav_hold, NavSplitHoldState::HudActive) {
            self.nav_hold = if self.bose_amp_present {
                NavSplitHoldState::ReleaseTailUntil(
                    now_ms.saturating_add(BOSE_NAV_SPLIT_HOLD_TAIL_MS),
                )
            } else {
                NavSplitHoldState::Inactive
            };
        }
        self.sync_nav_split(now_ms, continuity_connected)
    }

    pub(super) fn on_nav_volume_ui(
        &mut self,
        level: u8,
        max_level: u8,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        self.last_nav_vol_step = Some((level, max_level));
        let gain_db = if self.bose_amp_present {
            0.0
        } else {
            mazda_nav_step_to_gain_db(level, max_level)
        };
        self.emit_nav_gain_if_changed(gain_db, continuity_connected)
    }

    /// Reset audio-readiness dedup cache and emit the initial `SetAudioOutputReady` command sent
    /// first on `/run/cprxd/control.sock` connect.
    pub(super) fn take_audio_output_ready_on_connect(&mut self) -> Option<ContinuityCommand> {
        self.last_sent_audio_output_ready = None;
        self.emit_audio_output_ready_if_changed(self.audio_output_ready, true)
    }

    /// Reset Nav gain, Bose Nav split, and entertainment mute dedup caches and emit the initial
    /// audio control commands sent after `SetNightMode` on `/run/cprxd/control.sock` connect.
    pub(super) fn sync_audio_controls_on_connect(
        &mut self,
        mut push_continuity: impl FnMut(ContinuityCommand),
    ) {
        self.last_sent_nav_gain_db = None;
        self.last_sent_nav_split = None;
        self.last_sent_media_muted = None;
        if self.bose_amp_present {
            if let Some(cmd) = self.emit_nav_gain_if_changed(0.0, true) {
                push_continuity(cmd);
            }
            if let Some(cmd) =
                self.emit_nav_split_if_changed(true, self.nav_hold.is_holding(), true)
            {
                push_continuity(cmd);
            }
        } else if let Some((level, max_level)) = self.last_nav_vol_step {
            let gain_db = mazda_nav_step_to_gain_db(level, max_level);
            if let Some(cmd) = self.emit_nav_gain_if_changed(gain_db, true) {
                push_continuity(cmd);
            }
        }
        if let Some(cmd) = self.emit_media_muted_if_changed(self.media_muted, true) {
            push_continuity(cmd);
        }
    }

    pub(super) fn on_continuity_disconnected(&mut self) {
        self.last_sent_nav_gain_db = None;
        self.last_sent_nav_split = None;
        self.last_sent_audio_output_ready = None;
        self.last_sent_media_muted = None;
    }

    /// Reconcile the mutually exclusive `Voice` / `Call` HAL audio focus with `want` (derived from
    /// `ModeArbitrator` and `CallTimerTracker`). Returns `Some(DaemonDirective)` strictly on
    /// transient interruption entry (`PauseNativeUsbAudio`) or exit (`ResumeNativeUsbAudio`).
    pub(super) fn sync_voice_and_call_focus(
        &mut self,
        want: VoiceOrCallFocus,
        mut push_hal: impl FnMut(HalCommand),
    ) -> Option<DaemonDirective> {
        let prev = self.focus.voice_or_call;
        if want == prev {
            return None;
        }
        // Raise the newly active focus before dropping the previous one so `mzdd` transitions
        // directly between `Voice` and `Call` with zero intermediate dip to `Media`.
        if let Some(stream) = want.stream() {
            push_hal(HalCommand::SetAudioFocus {
                stream,
                active: true,
            });
        }
        if let Some(stream) = prev.stream() {
            push_hal(HalCommand::SetAudioFocus {
                stream,
                active: false,
            });
        }
        self.focus.voice_or_call = want;
        match (
            prev == VoiceOrCallFocus::None,
            want == VoiceOrCallFocus::None,
        ) {
            (true, false) => Some(DaemonDirective::PauseNativeUsbAudio),
            (false, true) => Some(DaemonDirective::ResumeNativeUsbAudio),
            _ => None,
        }
    }

    pub(super) fn on_alt_audio_changed(&mut self, active: bool) -> Option<HalCommand> {
        if active != self.focus.alt_audio_active {
            self.focus.alt_audio_active = active;
            return Some(HalCommand::SetAudioFocus {
                stream: MzdAudioStream::Nav,
                active,
            });
        }
        None
    }

    /// Clear all CarPlay audio focus state on disconnect or distinct-device takeover.
    /// Returns `Some(DaemonDirective::ResumeNativeUsbAudio)` iff a `Voice` or `Call` interruption
    /// was active.
    pub(super) fn reset_focus_on_carplay_disconnect(
        &mut self,
        mut push_hal: impl FnMut(HalCommand),
    ) -> Option<DaemonDirective> {
        let resume_usb = (self.focus.voice_or_call != VoiceOrCallFocus::None)
            .then_some(DaemonDirective::ResumeNativeUsbAudio);
        self.focus.voice_or_call = VoiceOrCallFocus::None;
        self.focus.alt_audio_active = false;
        for stream in [
            MzdAudioStream::Call,
            MzdAudioStream::Voice,
            MzdAudioStream::Nav,
        ] {
            push_hal(HalCommand::SetAudioFocus {
                stream,
                active: false,
            });
        }
        resume_usb
    }

    pub(super) fn tick_nav_split_tail(
        &mut self,
        now_ms: u64,
        continuity_connected: bool,
    ) -> Option<ContinuityCommand> {
        if let NavSplitHoldState::ReleaseTailUntil(dl) = self.nav_hold
            && now_ms >= dl
        {
            self.nav_hold = NavSplitHoldState::Inactive;
            return self.sync_nav_split(now_ms, continuity_connected);
        }
        None
    }
}
