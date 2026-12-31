// SPDX-License-Identifier: GPL-3.0-or-later
//! Live USB FM arbitration. The UI can lead the hardware while scrolling.
//! Keep the last accepted request until the HAL accepts a replacement.
//! Only a matching tuner-state transition can complete a requested handoff.

use super::ctx::SupervisorCtx;
use crate::subsystems::GuestSubsystems;
use greenlight_carplay::Entity;
use greenlight_kodo::state::{AudioSource, KodoEngine, Screen};
use mzd_protocol::{AckStatus, HalAck, HalCommand, RadioBand, TunerState};

const ACK_TIMEOUT_MS: u64 = 1_000;
// Allow the driver's bounded route retries plus one tuner status cycle.
const CONFIRM_TIMEOUT_MS: u64 = 6_500;
pub(super) const FM_DISABLED_NOTICE: &str = "FM requires Live USB Try (NA + Bose)";

pub(super) fn fm_ack_error_notice(status: AckStatus, request: Option<Request>) -> &'static str {
    match status {
        AckStatus::DisabledByPolicy => FM_DISABLED_NOTICE,
        AckStatus::InhibitedByReverse => "FM unavailable in Reverse",
        AckStatus::BlockedByInterlock => match request {
            Some(Request::Seek(_)) => "Wait for FM reception",
            _ => "FM unavailable during prompt or call",
        },
        _ => "Audio source unavailable",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    Tune(u32),
    Seek(bool),
    Release(Entity),
}

impl Request {
    pub(super) fn command(self) -> HalCommand {
        match self {
            Self::Tune(freq_khz) => HalCommand::TuneRadio {
                band: RadioBand::Fm,
                freq_khz,
            },
            Self::Seek(up) => HalCommand::SeekRadio { up },
            Self::Release(_) => HalCommand::ReleaseTuner,
        }
    }
}

struct Pending {
    id: u32,
    request: Request,
    deadline_ms: u64,
}

#[derive(Default)]
pub(super) struct NativeFm {
    // At most one unacknowledged request. New detents replace the queued target.
    queued: Option<Request>,
    sent: Option<Pending>,
    accepted: Option<Pending>,
    // None until replay on this connection. An older driver can advertise a
    // tuner but cannot confirm physical acquisition or release.
    observed: Option<TunerState>,
    confirmed: Option<u32>,
    fm_visible: bool,
    // Last observed result. USB can replace FM while the accessory still owns audio.
    phone_yielded: bool,
    handoff: Option<Entity>,
    expected_owner: Option<(Entity, u64)>,
    retry_at_ms: Option<u64>,
}

impl NativeFm {
    pub(super) fn reset_hal(&mut self) {
        *self = Self {
            phone_yielded: self.phone_yielded,
            // The receiver is independent of the HAL connection.
            expected_owner: self.expected_owner,
            ..Self::default()
        };
    }

    // Coalesce repeated selections while waiting for the phone's reply. An
    // unacknowledged transfer must never become permanent local ownership.
    fn yielding_phone(&self) -> bool {
        self.expected_owner
            .map_or(self.phone_yielded, |(target, _)| {
                target == Entity::Accessory
            })
    }

    pub(super) fn ready(&self) -> bool {
        !matches!(self.observed, None | Some(TunerState::Unavailable))
    }

    pub(super) fn is_unavailable(&self) -> bool {
        self.observed == Some(TunerState::Unavailable)
    }

    pub(super) fn is_active(&self) -> bool {
        self.observed == Some(TunerState::Tuned)
    }

    pub(super) fn observe_tuner_state(&mut self, state: TunerState) {
        self.observed = Some(state);
    }

    pub(super) fn mark_unavailable(&mut self) {
        self.observed = Some(TunerState::Unavailable);
        self.confirmed = None;
        self.handoff = None;
        self.queued = None;
        self.sent = None;
        self.accepted = None;
        self.retry_at_ms = None;
    }

    pub(super) fn accepts_metadata(&self, khz: u32) -> bool {
        self.observed == Some(TunerState::Tuned)
            && self.confirmed == Some(khz)
            && self.queued.is_none()
            && self.sent.is_none()
            && self.accepted.is_none()
    }

    fn notice(engine: &mut KodoEngine, message: &str, secs: f32) {
        let frame = engine.frame();
        if frame.awake && frame.screen != Screen::Reverse {
            engine.set_status_notice_for(message, secs);
        }
    }

    fn select(&mut self, request: Request) {
        self.handoff = None;
        self.queued = Some(request);
        self.retry_at_ms = None;
    }

    pub(super) fn seek(&mut self, up: bool, engine: &mut KodoEngine) {
        if self.confirmed.is_some_and(|khz| self.accepts_metadata(khz)) {
            self.select(Request::Seek(up));
        } else {
            Self::notice(engine, "Wait for FM reception", 2.0);
        }
    }

    pub(super) fn dispatched(&mut self, id: Option<u32>, now_ms: u64, engine: &mut KodoEngine) {
        let Some(request) = self.queued.take() else {
            return;
        };
        if let Some(id) = id {
            self.sent = Some(Pending {
                id,
                request,
                deadline_ms: now_ms.saturating_add(ACK_TIMEOUT_MS),
            });
        } else {
            self.failed(request, now_ms, engine, "FM control unavailable");
        }
    }

    fn failed(&mut self, request: Request, now_ms: u64, engine: &mut KodoEngine, message: &str) {
        // Retry an interrupted return once. Never replay a seek or supersede a newer intent.
        let idle = self.queued.is_none() && self.sent.is_none();
        if idle && matches!(request, Request::Release(_)) && self.retry_at_ms.is_none() {
            self.queued = Some(request);
            self.retry_at_ms = Some(now_ms.saturating_add(500));
        } else if idle && let Some(previous) = self.confirmed {
            engine.set_tuned_freq_silent(previous);
        }
        Self::notice(engine, message, 3.0);
    }

    pub(super) fn on_ack(
        &mut self,
        id: u32,
        ack: &HalAck,
        now_ms: u64,
        engine: &mut KodoEngine,
    ) -> bool {
        let Some(mut pending) = self.sent.take_if(|p| p.id == id) else {
            return false;
        };
        if ack.status != AckStatus::Ok {
            let notice = fm_ack_error_notice(ack.status, Some(pending.request));
            if ack.status == AckStatus::DisabledByPolicy {
                self.mark_unavailable();
                engine.set_fm_tuner_available(false);
                Self::notice(engine, notice, 3.0);
            } else {
                self.failed(pending.request, now_ms, engine, notice);
            }
        } else {
            pending.deadline_ms = now_ms.saturating_add(CONFIRM_TIMEOUT_MS);
            self.accepted = Some(pending);
        }
        true
    }

    /// The HAL replays state on GuestReady. An unsolicited observation (including
    /// a replay) changes our view of the hardware but cannot transfer phone audio.
    pub(super) fn on_tuner_state(
        &mut self,
        state: TunerState,
        freq_khz: u32,
        engine: &mut KodoEngine,
    ) {
        self.observed = Some(state);
        let idle = self.queued.is_none() && self.sent.is_none();
        match state {
            TunerState::Tuning | TunerState::Releasing => {}
            TunerState::Tuned => {
                if let Some(p) = &self.accepted {
                    match p.request {
                        Request::Release(_) => return,
                        Request::Tune(target) if target != freq_khz => return,
                        Request::Tune(_) | Request::Seek(_) => {}
                    }
                    self.accepted = None;
                    if idle && !self.yielding_phone() {
                        self.handoff = Some(Entity::Accessory);
                    }
                }
                self.confirmed = Some(freq_khz);
                if idle {
                    let dial = (engine.frame().audio.tuned_freq * 1000.0).round() as u32;
                    if dial != freq_khz {
                        engine.set_tuned_freq_silent(freq_khz);
                        engine.clear_live_rds();
                    }
                }
            }
            TunerState::Released => {
                self.confirmed = None;
                engine.clear_live_rds();
                self.handoff = None;
                if let Some(p) = self.accepted.take()
                    && let Request::Release(owner) = p.request
                    && idle
                {
                    self.handoff = Some(owner);
                }
            }
            TunerState::Unavailable | TunerState::Lost => {
                // Involuntary loss (including ACC-OFF, Reverse, or a tune timeout)
                // must never enqueue a return to the phone while FM is selected.
                let previous = self.confirmed.take();
                let request = self.accepted.take().map(|p| p.request);
                if state == TunerState::Unavailable {
                    self.queued = None;
                    self.sent = None;
                    self.retry_at_ms = None;
                }
                self.handoff = None;
                engine.clear_live_rds();
                if previous.is_some() || request.is_some() {
                    gl_warn!(
                        "FM_STATION_UNCONFIRMED state={state:?} request={request:?} previous_khz={previous:?}"
                    );
                    Self::notice(engine, "FM signal unconfirmed", 3.0);
                }
            }
        }
    }

    pub(super) fn update(
        &mut self,
        engine: &mut KodoEngine,
        subsys: &mut GuestSubsystems,
        selection: Option<AudioSource>,
        frequency: Option<u32>,
        now_ms: u64,
    ) -> Option<Request> {
        let phone = subsys.take_carplay_media_request();
        let frame = engine.frame();
        let visible = frame.screen == Screen::Fm && frame.audio.source == AudioSource::Fm;
        let entering = visible && !self.fm_visible;
        if frame.screen != Screen::Reverse && !subsys.carplay_focus().is_borrowed_by_controller() {
            self.fm_visible = visible;
        }
        let current = self
            .queued
            .or_else(|| self.sent.as_ref().map(|p| p.request))
            .or_else(|| self.accepted.as_ref().map(|p| p.request));
        let busy = current.is_some()
            || matches!(
                self.observed,
                Some(TunerState::Tuning | TunerState::Tuned | TunerState::Releasing)
            );
        let reenter = entering && (!busy || matches!(current, Some(Request::Release(_))));
        // A final USB selection supersedes earlier FM detents from this same frame.
        if selection != Some(AudioSource::Usb)
            && (frequency.is_some() || selection == Some(AudioSource::Fm) || reenter)
        {
            let khz = frequency.unwrap_or_else(|| (frame.audio.tuned_freq * 1000.0).round() as u32);
            self.select(Request::Tune(khz));
        } else if selection == Some(AudioSource::Usb) || phone {
            let owner = if selection == Some(AudioSource::Usb) {
                Entity::Accessory
            } else {
                Entity::Controller
            };
            if busy || self.yielding_phone() || self.handoff.is_some() {
                self.select(Request::Release(owner));
            }
        }

        if let Some(p) = self.sent.take_if(|p| now_ms >= p.deadline_ms) {
            gl_warn!("FM_CONFIRM_TIMEOUT id={} request={:?}", p.id, p.request);
            self.failed(p.request, now_ms, engine, "Audio change unconfirmed");
        }
        if !self.reconcile_phone_audio(engine, subsys, now_ms) {
            return None;
        }
        if self.sent.is_some() || self.retry_at_ms.is_some_and(|at| now_ms < at) {
            return None;
        }
        self.queued
    }

    pub(super) fn update_unavailable(
        &mut self,
        engine: &mut KodoEngine,
        subsys: &mut GuestSubsystems,
        now_ms: u64,
    ) {
        let phone = subsys.take_carplay_media_request();
        self.queued = None;
        self.sent = None;
        self.accepted = None;
        self.retry_at_ms = None;
        self.confirmed = None;
        self.fm_visible = false;
        if self.handoff == Some(Entity::Accessory) {
            self.handoff = None;
        }
        if phone && self.yielding_phone() {
            self.handoff = Some(Entity::Controller);
        }
        let _ = self.reconcile_phone_audio(engine, subsys, now_ms);
    }

    fn reconcile_phone_audio(
        &mut self,
        engine: &mut KodoEngine,
        subsys: &mut GuestSubsystems,
        now_ms: u64,
    ) -> bool {
        if !subsys.modes.carplay_connected() {
            self.handoff = None;
            self.expected_owner = None;
            self.phone_yielded = false;
        }
        if !engine.frame().awake
            || engine.hw_reverse_engaged()
            || engine.frame().screen == Screen::Reverse
            || !subsys.can_switch_main_audio()
        {
            // A long call can keep the hardware on its temporary source.
            // Give the HAL a full confirmation window once media is available.
            if let Some(p) = &mut self.accepted {
                p.deadline_ms = now_ms.saturating_add(CONFIRM_TIMEOUT_MS);
            }
            return false;
        }
        if let Some(p) = self.accepted.take_if(|p| now_ms >= p.deadline_ms)
            && self.sent.is_none()
            && self.queued.is_none()
        {
            gl_warn!("FM_CONFIRM_TIMEOUT id={} request={:?}", p.id, p.request);
            self.failed(p.request, now_ms, engine, "Audio change unconfirmed");
        }

        if self.sent.is_none()
            && self.queued.is_none()
            && self.accepted.is_none()
            && let Some(owner) = self.handoff.take()
        {
            if self.expected_owner.is_none() && subsys.modes.main_audio_permanent_owner() == owner {
                self.phone_yielded = owner == Entity::Accessory;
            } else {
                subsys.request_main_audio(owner, now_ms);
                self.expected_owner = Some((owner, now_ms.saturating_add(3_000)));
                gl_log!("FM_MAIN_AUDIO_REQUEST owner={owner:?}");
            }
        }
        if let Some((owner, deadline)) = self.expected_owner {
            let observed = subsys.modes.main_audio_permanent_owner();
            if owner == observed || now_ms >= deadline {
                self.phone_yielded = observed == Entity::Accessory;
                self.expected_owner = None;
                if owner == observed {
                    gl_log!("FM_MAIN_AUDIO_CONFIRMED owner={observed:?}");
                } else {
                    gl_warn!("FM_MAIN_AUDIO_UNCONFIRMED expected={owner:?} observed={observed:?}");
                    Self::notice(engine, "CarPlay audio change unconfirmed", 3.0);
                }
            }
        }
        true
    }
}

/// Last UI intent in a single frame, before a new command is sent to the HAL.
#[derive(Default)]
pub(super) struct FmInputs {
    pub(super) selection: Option<AudioSource>,
    pub(super) frequency: Option<u32>,
}

impl SupervisorCtx {
    pub(super) fn live_fm(&self) -> bool {
        self.fm_opt_in && self.display_cache.last_live_usb_try
    }

    fn is_hardware_cmu(&self) -> bool {
        self.hal.board_id() == Some("mazda-gen1-cmu")
    }

    pub(super) fn fm_tuner_available(&self) -> bool {
        if !self.hal.is_connected()
            || self.hal.has_tuner() != Some(true)
            || self.native_fm.is_unavailable()
        {
            return false;
        }
        if self.is_hardware_cmu() {
            self.live_fm()
        } else {
            true
        }
    }

    pub(super) fn sync_fm_tuner_availability(&mut self) {
        let available = self.fm_tuner_available();
        self.engine.set_fm_tuner_available(available);
        self.subsys
            .set_native_fm_active(available && self.native_fm.is_active());
    }

    pub(super) fn show_fm_disabled_notice(&mut self) {
        if self.engine.frame().awake && !self.is_reverse_engaged() {
            self.engine.set_status_notice_for(FM_DISABLED_NOTICE, 3.0);
        }
    }

    pub(super) fn handle_non_live_fm_nack(&mut self, status: AckStatus) {
        if status == AckStatus::DisabledByPolicy {
            self.native_fm.mark_unavailable();
            self.sync_fm_tuner_availability();
        }
        if self.engine.frame().awake && !self.is_reverse_engaged() {
            self.engine
                .set_status_notice_for(fm_ack_error_notice(status, None), 3.0);
        }
    }

    pub(super) fn flush_native_fm(&mut self, inputs: FmInputs, now_ms: u64) {
        if !self.live_fm() {
            return;
        }
        if !self.fm_tuner_available() {
            self.native_fm
                .update_unavailable(&mut self.engine, &mut self.subsys, now_ms);
            return;
        }
        let Some(request) = self.native_fm.update(
            &mut self.engine,
            &mut self.subsys,
            inputs.selection,
            inputs.frequency,
            now_ms,
        ) else {
            return;
        };
        let id = if self.hal.has_tuner() == Some(true) && self.native_fm.ready() {
            self.hal.send_hal(request.command())
        } else {
            gl_warn!("FM_UNAVAILABLE request={request:?}");
            None
        };
        self.native_fm.dispatched(id, now_ms, &mut self.engine);
    }
}
