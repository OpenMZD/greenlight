// SPDX-License-Identifier: GPL-3.0-or-later
//! Remote `ContinuityEvent::ModesChanged` screen borrow/unborrow, permanent ownership,
//! and Accessory yield reconciliation for [`CarPlayFocusController`].

use super::{CarPlayFocus, CarPlayFocusController, FocusClock, FocusOutboxes, transient_transfer};
use greenlight_carplay::{
    ContinuityCommand, Entity, ModeArbitrator, ModeChangeRequest, ModeStateSnapshot,
    ModeTransferType, ResourceKind,
};
use greenlight_kodo::state::{KodoEngine, KodoInput, Screen};

#[derive(Debug, Clone, Copy)]
struct BorrowedScreenRestore {
    prev_screen: Screen,
    was_backgrounded: bool,
}

impl CarPlayFocusController {
    pub(in crate::subsystems) fn take_media_request(&mut self) -> bool {
        std::mem::take(&mut self.media_requested)
    }

    // Ignore our own delayed ModesChanged echo so it cannot cancel a later FM selection.
    pub(in crate::subsystems) fn expect_audio_echo(
        &mut self,
        entity: Entity,
        now_ms: u64,
        modes: &ModeArbitrator,
    ) {
        self.pending_controller_main_audio_until_ms = (entity == Entity::Controller
            && modes.main_audio_permanent_owner() != Entity::Controller)
            .then(|| now_ms.saturating_add(3_000));
    }

    fn observe_audio_owner(
        &mut self,
        snapshot: &ModeStateSnapshot,
        modes: &ModeArbitrator,
        now_ms: u64,
    ) {
        if snapshot.main_audio_permanent_owner == Entity::Controller
            && modes.main_audio_permanent_owner() != Entity::Controller
            && !snapshot.main_audio_borrowed
            && snapshot.speech.is_none()
            && snapshot.phone_call.is_none()
        {
            let expected_echo = self
                .pending_controller_main_audio_until_ms
                .take()
                .is_some_and(|until| now_ms < until);
            if !expected_echo {
                self.media_requested = true;
            }
        } else if self
            .pending_controller_main_audio_until_ms
            .is_some_and(|until| now_ms >= until)
        {
            self.pending_controller_main_audio_until_ms = None;
        }
    }

    pub(in crate::subsystems) fn on_modes_changed(
        &mut self,
        snapshot: &ModeStateSnapshot,
        bt_pairing_active: bool,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        if let CarPlayFocus::Foreground { entering_until_ms } = &mut self.focus
            && snapshot.carplay_connected
            && snapshot.screen_permanent_owner == Entity::Controller
            && !snapshot.screen_borrowed
        {
            *entering_until_ms = 0;
        }
        let in_focus_grace = self.focus.in_focus_grace(clock.now_ms);
        let prev_call_ctrl = modes.phone_call_owner() == Some(Entity::Controller);
        let prev_speech_ctrl = modes.speech_state().map(|s| s.entity) == Some(Entity::Controller);
        let call_ctrl_now = snapshot.phone_call == Some(Entity::Controller);
        let speech_ctrl_now = snapshot.speech.map(|s| s.entity) == Some(Entity::Controller);
        if !call_ctrl_now {
            self.borrow_suppression.call = false;
        }
        if !speech_ctrl_now {
            self.borrow_suppression.speech = false;
        }

        let prev_remote_borrowed = self.remote_screen.borrowed;
        let remote_borrowed_now =
            snapshot.screen_owner == Entity::Controller && snapshot.screen_borrowed;
        self.remote_screen.borrowed = remote_borrowed_now;
        self.remote_screen.owner = snapshot.carplay_connected.then_some(snapshot.screen_owner);

        let is_bg = self.focus.is_backgrounded();
        let is_borrowed = self.focus.is_borrowed_by_controller();
        let unsuppressed_call = call_ctrl_now && !self.borrow_suppression.call;
        let unsuppressed_speech = speech_ctrl_now && !self.borrow_suppression.speech;
        let pure_transient = snapshot.screen_borrowed
            && !call_ctrl_now
            && !speech_ctrl_now
            && (!is_bg || !prev_remote_borrowed || is_borrowed);
        let controller_borrowing = snapshot.screen_owner == Entity::Controller
            && (snapshot.screen_borrowed
                || (call_ctrl_now && !prev_call_ctrl)
                || (speech_ctrl_now && !prev_speech_ctrl)
                || is_borrowed)
            && (unsuppressed_call || unsuppressed_speech || pure_transient);

        let prev_main_audio = modes.main_audio_owner();
        let _ = modes.set_turn_by_turn(snapshot.turn_by_turn);
        let _ = modes.set_phone_call(snapshot.phone_call);
        let _ = modes.set_speech(snapshot.speech);
        if !bt_pairing_active && snapshot.carplay_connected {
            self.observe_audio_owner(snapshot, modes, clock.now_ms);
            modes.sync_main_audio_snapshot(
                snapshot.main_audio_permanent_owner,
                snapshot.main_audio_owner,
                snapshot.main_audio_borrowed,
            );
            let new_main_audio = modes.main_audio_owner();
            if new_main_audio != prev_main_audio {
                gl_log!(
                    "CARPLAY_MAIN_AUDIO: {:?} -> {:?} (perm={:?} borrowed={})",
                    prev_main_audio,
                    new_main_audio,
                    modes.main_audio_permanent_owner(),
                    modes.is_borrowed(ResourceKind::MainAudio),
                );
            }
        }

        if engine.hw_reverse_engaged() {
            if let CarPlayFocus::Backgrounded {
                pending_accessory_sync,
                ..
            } = &mut self.focus
                && modes.carplay_connected()
                && snapshot.carplay_connected
                && snapshot.screen_owner == Entity::Controller
                && !controller_borrowing
            {
                *pending_accessory_sync = true;
                Self::clear_local_controller_screen_borrow(modes);
                Self::set_local_mode_screen_owner(modes, Entity::Accessory);
            }
            return;
        }
        if bt_pairing_active || !modes.carplay_connected() {
            return;
        }

        if snapshot.carplay_connected && controller_borrowing {
            self.apply_controller_borrow(
                unsuppressed_call || unsuppressed_speech,
                modes,
                engine,
                clock.now_s,
                out,
            );
        } else if let CarPlayFocus::BorrowedByController {
            prev_screen,
            was_backgrounded,
        } = self.focus
        {
            self.apply_controller_unborrow(
                BorrowedScreenRestore {
                    prev_screen,
                    was_backgrounded,
                },
                snapshot,
                clock,
                modes,
                engine,
                out,
            );
        } else if snapshot.carplay_connected && snapshot.screen_owner == Entity::Controller {
            self.apply_controller_permanent_take(clock, modes, engine, out);
        } else if !in_focus_grace
            && (engine.frame().screen == Screen::CarPlay
                || self.pending_foreground_since_ms.is_some())
        {
            self.apply_accessory_yield(
                snapshot,
                call_ctrl_now,
                speech_ctrl_now,
                modes,
                engine,
                clock.now_s,
            );
        }
    }

    fn apply_controller_borrow(
        &mut self,
        call_or_speech_borrow: bool,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        now_s: f64,
        out: &mut FocusOutboxes<'_>,
    ) {
        let (prev_screen, was_backgrounded) = match self.focus {
            CarPlayFocus::BorrowedByController {
                prev_screen,
                was_backgrounded,
            } => (prev_screen, was_backgrounded),
            other => (
                if engine.frame().screen != Screen::CarPlay {
                    engine.frame().screen
                } else {
                    Screen::Home
                },
                other.is_backgrounded(),
            ),
        };
        self.focus = CarPlayFocus::BorrowedByController {
            prev_screen,
            was_backgrounded,
        };
        if !call_or_speech_borrow {
            let _ = modes.apply_remote_mode_change(&ModeChangeRequest {
                screen: Some(transient_transfer(
                    ModeTransferType::Borrow,
                    Entity::Controller,
                )),
                ..Default::default()
            });
        }
        self.pending_foreground_since_ms = None;
        engine.clear_pending_carplay_foreground();
        engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), now_s);
        out.push_continuity(ContinuityCommand::RequestKeyframe);
    }

    fn apply_controller_unborrow(
        &mut self,
        restore: BorrowedScreenRestore,
        snapshot: &ModeStateSnapshot,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        Self::clear_local_controller_screen_borrow(modes);
        if restore.was_backgrounded || snapshot.screen_owner == Entity::Accessory {
            self.focus = CarPlayFocus::Backgrounded {
                pending_accessory_sync: false,
                reassert_until_ms: 0,
                explicit_connect: false,
            };
            Self::set_local_mode_screen_owner(modes, Entity::Accessory);
            if engine.frame().screen == Screen::CarPlay {
                engine.handle_input(KodoInput::GoScreen(restore.prev_screen), clock.now_s);
            }
            if restore.was_backgrounded && snapshot.screen_owner == Entity::Controller {
                self.reassert_accessory_screen_if_due(clock.now_ms, out);
            }
        } else {
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: 0,
            };
        }
    }

    fn apply_controller_permanent_take(
        &mut self,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        if self.focus.is_backgrounded() {
            Self::clear_local_controller_screen_borrow(modes);
            Self::set_local_mode_screen_owner(modes, Entity::Accessory);
            self.reassert_accessory_screen_if_due(clock.now_ms, out);
        } else if self.pending_foreground_since_ms.is_some()
            && !engine.is_pending_carplay_foreground()
            && engine.frame().screen != Screen::CarPlay
        {
            self.sync_local_screen_owner(
                Self::normalize_accessory_sync_screen(engine.frame().screen),
                clock.now_ms,
                modes,
                engine,
                out,
            );
        } else if engine.frame().awake {
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: 0,
            };
            Self::set_local_mode_screen_owner(modes, Entity::Controller);
            if self.pending_foreground_since_ms.is_some() && !engine.frame().carplay.video_ready {
                out.push_continuity(ContinuityCommand::RequestKeyframe);
            } else {
                self.pending_foreground_since_ms = None;
                engine.clear_pending_carplay_foreground();
                engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), clock.now_s);
                out.push_continuity(ContinuityCommand::RequestKeyframe);
            }
        }
    }

    fn apply_accessory_yield(
        &mut self,
        snapshot: &ModeStateSnapshot,
        call_ctrl_now: bool,
        speech_ctrl_now: bool,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.pending_foreground_since_ms = None;
        engine.clear_pending_carplay_foreground();
        if !snapshot.screen_borrowed && snapshot.screen_permanent_owner == Entity::Accessory {
            self.focus = CarPlayFocus::Backgrounded {
                pending_accessory_sync: false,
                reassert_until_ms: 0,
                explicit_connect: false,
            };
            self.borrow_suppression.call = call_ctrl_now;
            self.borrow_suppression.speech = speech_ctrl_now;
            engine.disarm_boot_auto_launch();
            Self::clear_local_controller_screen_borrow(modes);
            Self::set_local_mode_screen_owner(modes, Entity::Accessory);
        }
        if engine.frame().screen == Screen::CarPlay {
            engine.handle_input(KodoInput::ToggleReturnFromCarPlay, now_s);
        }
    }
}
