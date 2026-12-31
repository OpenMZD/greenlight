// SPDX-License-Identifier: GPL-3.0-or-later
//! CarPlay session attach/detach focus arbitration, exhaustive [`ModeEffect`] dispatch,
//! and level-driven FMVSS 111 Reverse `Borrow`/`Unborrow` synchronization.

use super::{
    CARPLAY_FOCUS_GRACE_MS, CarPlayFocus, CarPlayFocusController, FocusClock, FocusOutboxes,
    take_anytime, transient_transfer,
};
use crate::subsystems::buttons::DaemonDirective;
use greenlight_carplay::{
    ContinuityCommand, Entity, ModeArbitrator, ModeChangeRequest, ModeEffect, ModeTransferType,
};
use greenlight_kodo::state::{HOME_STOP_CARPLAY, KodoEngine, KodoInput, LifecycleOpState, Screen};

/// Classification of how an incoming CarPlay session attaches relative to the prior session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::subsystems) enum ConnectKind {
    /// Normal idle-to-connected attach (or disconnect).
    #[default]
    Normal,
    /// Same physical phone replaced its active RTSP session (`session_id` advanced without an
    /// intervening `SessionState { connected: false }`). Tears down superseded session state and
    /// runs fresh-connect focus arbitration while preserving `Backgrounded` (`#73`).
    SamePhoneReplacement,
    /// Different physical phone attached (`eval.distinct_device`). Clears `was_backgrounded`
    /// and allows foregrounding the newly arrived phone.
    DistinctDevice,
}

impl ConnectKind {
    #[inline]
    pub(in crate::subsystems) const fn is_distinct_device(self) -> bool {
        matches!(self, Self::DistinctDevice)
    }

    #[inline]
    pub(in crate::subsystems) const fn forces_fresh_session(self) -> bool {
        matches!(self, Self::SamePhoneReplacement | Self::DistinctDevice)
    }
}

/// Context passed when CarPlay attaches (`SessionState(true)` or DMABUF live fallback).
#[derive(Debug, Clone, Copy)]
pub(in crate::subsystems) struct SessionConnectContext {
    pub(in crate::subsystems) connect_kind: ConnectKind,
    pub(in crate::subsystems) target_mismatch: bool,
    pub(in crate::subsystems) bt_pairing_active: bool,
    pub(in crate::subsystems) clock: FocusClock,
}

#[derive(Debug, Clone, Copy)]
struct PrevConnectIntent {
    was_backgrounded: bool,
    explicit_connect_requested: bool,
    resume_on_reconnect: bool,
}

impl CarPlayFocusController {
    /// Idempotent, level-driven hardware Reverse synchronization against the single authoritative
    /// Reverse owner (`KodoEngine::hw_reverse_engaged()` + synchronized `ModeArbitrator`).
    pub(in crate::subsystems) fn sync_reverse_state(
        &mut self,
        hw_reverse: bool,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        if hw_reverse {
            self.enter_reverse(modes, engine, clock.now_s, out);
        } else if modes.is_reverse_active() || engine.hw_reverse_engaged() {
            self.exit_reverse(clock, modes, engine, out);
        }
    }

    fn enter_reverse(
        &mut self,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        now_s: f64,
        out: &mut FocusOutboxes<'_>,
    ) {
        let was_active = modes.is_reverse_active();
        self.pending_foreground_since_ms = None;
        let _ = modes.set_reverse_engaged(true);
        if !was_active {
            let carplay_owns_screen = modes.carplay_connected()
                && (modes.screen_permanent_owner() == Entity::Controller
                    || self.focus.is_borrowed_by_controller());
            if carplay_owns_screen {
                self.reverse_sent_carplay_borrow = true;
                let req = ModeChangeRequest {
                    screen: Some(transient_transfer(
                        ModeTransferType::Borrow,
                        Entity::Accessory,
                    )),
                    ..Default::default()
                };
                out.push_continuity(ContinuityCommand::ChangeModes { request: req });
            } else {
                self.reverse_sent_carplay_borrow = false;
            }
        }
        if !engine.hw_reverse_engaged() || engine.frame().screen != Screen::Reverse {
            engine.handle_input(KodoInput::ReverseChanged { engaged: true }, now_s);
        }
    }

    fn exit_reverse(
        &mut self,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        let _ = modes.set_reverse_engaged(false);
        let sent_borrow = std::mem::take(&mut self.reverse_sent_carplay_borrow);
        // Drive `engine` FIRST so CarPlay focus/modes reconcile against the exact post-Reverse
        // destination (`Screen::CarPlay` vs native `Home`/`Settings`/`FM`/`Maps`).
        engine.handle_input(KodoInput::ReverseChanged { engaged: false }, clock.now_s);
        let dest_screen = engine.frame().screen;

        if sent_borrow {
            if !modes.carplay_connected() {
                return;
            }
            if dest_screen == Screen::CarPlay
                && matches!(self.focus, CarPlayFocus::Foreground { .. })
            {
                self.focus = CarPlayFocus::Foreground {
                    entering_until_ms: clock.now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
                };
            }
            let req = ModeChangeRequest {
                screen: Some(transient_transfer(
                    ModeTransferType::Unborrow,
                    Entity::Accessory,
                )),
                ..Default::default()
            };
            out.push_continuity(ContinuityCommand::ChangeModes { request: req });
            if dest_screen == Screen::CarPlay {
                out.push_continuity(ContinuityCommand::RequestKeyframe);
            } else if matches!(self.focus, CarPlayFocus::Foreground { .. }) {
                self.sync_local_screen_owner(
                    Self::normalize_accessory_sync_screen(dest_screen),
                    clock.now_ms,
                    modes,
                    engine,
                    out,
                );
            }
        } else if dest_screen == Screen::CarPlay && modes.carplay_connected() {
            self.borrow_suppression.clear();
            let ios_already_controller = self.remote_screen.owner == Some(Entity::Controller);
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: clock.now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
            };
            Self::set_local_mode_screen_owner(modes, Entity::Controller);
            if !ios_already_controller {
                Self::push_reclaim_controller_screen(out, None);
            } else {
                out.push_continuity(ContinuityCommand::RequestKeyframe);
            }
            out.push_directive(DaemonDirective::StopNativeUsbAudio);
        } else if let CarPlayFocus::Backgrounded {
            pending_accessory_sync,
            ..
        } = &mut self.focus
            && *pending_accessory_sync
        {
            *pending_accessory_sync = false;
            if modes.carplay_connected() {
                Self::clear_local_controller_screen_borrow(modes);
                Self::set_local_mode_screen_owner(modes, Entity::Accessory);
                self.reassert_accessory_screen_if_due(clock.now_ms, out);
            }
        } else if modes.carplay_connected() && matches!(self.focus, CarPlayFocus::Foreground { .. })
        {
            self.sync_local_screen_owner(
                Self::normalize_accessory_sync_screen(dest_screen),
                clock.now_ms,
                modes,
                engine,
                out,
            );
        }
    }

    /// Reconcile `CarPlayFocus`, `ModeArbitrator`, and `KodoEngine` when CarPlay attaches or
    /// detaches. Returns `(fresh_connect, was_disconnected_edge)`.
    pub(in crate::subsystems) fn on_carplay_connection_changed(
        &mut self,
        connected: bool,
        ctx: SessionConnectContext,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) -> (bool, bool) {
        let was = modes.carplay_connected();
        let prev_focus = self.focus;
        let replaced_active = connected && was && ctx.connect_kind.forces_fresh_session();
        let was_backgrounded =
            prev_focus.is_backgrounded() && !ctx.connect_kind.is_distinct_device();
        let was_foreground_carplay = was
            && !prev_focus.is_backgrounded()
            && (matches!(prev_focus, CarPlayFocus::Foreground { .. })
                || engine.frame().screen == Screen::CarPlay
                || modes.screen_permanent_owner() == Entity::Controller);
        let (explicit_connect_requested, resume_on_reconnect) = match prev_focus {
            CarPlayFocus::Disconnected {
                explicit_connect,
                resume_on_reconnect,
                ..
            } => (explicit_connect, resume_on_reconnect),
            CarPlayFocus::Backgrounded {
                explicit_connect, ..
            } => (explicit_connect, false),
            CarPlayFocus::Foreground { .. } | CarPlayFocus::BorrowedByController { .. } => {
                (false, false)
            }
        };
        let restore_after_borrow = if !connected || (replaced_active && was_backgrounded) {
            match prev_focus {
                CarPlayFocus::BorrowedByController { prev_screen, .. } => Some(prev_screen),
                CarPlayFocus::Disconnected { .. }
                | CarPlayFocus::Foreground { .. }
                | CarPlayFocus::Backgrounded { .. } => None,
            }
        } else {
            None
        };

        let effects = if connected {
            modes.on_carplay_connected()
        } else {
            modes.on_carplay_disconnected()
        };
        if !connected {
            self.media_requested = false;
            self.pending_controller_main_audio_until_ms = None;
            self.pending_foreground_since_ms = None;
            engine.clear_pending_carplay_foreground();
            self.focus = CarPlayFocus::Disconnected {
                user_backgrounded: prev_focus.is_backgrounded() && !explicit_connect_requested,
                explicit_connect: explicit_connect_requested,
                resume_on_reconnect: was_foreground_carplay && !explicit_connect_requested,
            };
        }
        self.apply_mode_effects(
            &effects,
            ctx.bt_pairing_active,
            engine,
            ctx.clock.now_s,
            out,
        );
        if connected && (was_backgrounded || ctx.target_mismatch) {
            engine.disarm_boot_auto_launch();
            if ctx.target_mismatch {
                engine.disarm_explicit_launch();
            }
        }
        engine.handle_input(KodoInput::CarPlayConnected(connected), ctx.clock.now_s);
        if let Some(restore) = restore_after_borrow
            && !engine.hw_reverse_engaged()
            && engine.frame().screen != restore
        {
            engine.handle_input(KodoInput::GoScreen(restore), ctx.clock.now_s);
        }

        if replaced_active {
            self.reset_on_carplay_disconnect();
        }
        let fresh_connect = connected && (!was || ctx.connect_kind.forces_fresh_session());
        if fresh_connect {
            let intent = PrevConnectIntent {
                was_backgrounded,
                explicit_connect_requested,
                resume_on_reconnect,
            };
            self.apply_fresh_connect_focus(intent, ctx, modes, engine, out);
        }
        (fresh_connect, !connected && was)
    }

    /// Reclaim foreground CarPlay ownership on an ALREADY-CONNECTED session after an in-session
    /// identity refresh (`bt_mac: None -> Some(mac)`) proves the session is the deferred explicit
    /// target that was initially backgrounded with `Take(Accessory)` on a name mismatch.
    ///
    /// Unlike [`Self::apply_fresh_connect_focus`], iOS already received `Take(Accessory)` for this
    /// live session, so we MUST explicitly emit `ChangeModes(Take Controller)`,
    /// `RequestUi { url: "" }`, and `RequestKeyframe` to instruct iOS to resume projecting CarPlay
    /// video.
    pub(in crate::subsystems) fn promote_deferred_explicit_target(
        &mut self,
        bt_pairing_active: bool,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        if !self.has_backgrounded_explicit_connect() || !modes.carplay_connected() {
            return;
        }
        let rev_hw = engine.hw_reverse_engaged();
        let frame = engine.frame();
        let kodo_allows_foreground = frame.awake
            && !rev_hw
            && !bt_pairing_active
            && !frame.pairing.session.is_active()
            && frame.confirm.active.is_none()
            && matches!(frame.lifecycle_op_visible, LifecycleOpState::Idle)
            && !frame.pairing.horizon.is_device_horizon_open();
        if !kodo_allows_foreground {
            self.disarm_backgrounded_explicit_connect();
            return;
        }
        self.borrow_suppression.clear();
        self.focus = CarPlayFocus::Foreground {
            entering_until_ms: clock.now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
        };
        Self::set_local_mode_screen_owner(modes, Entity::Controller);
        Self::push_reclaim_controller_screen(out, None);
        out.push_directive(DaemonDirective::StopNativeUsbAudio);
        if frame.carplay.video_ready {
            self.pending_foreground_since_ms = None;
            engine.clear_pending_carplay_foreground();
            engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), clock.now_s);
        } else {
            self.pending_foreground_since_ms = Some(clock.now_ms);
            engine.arm_pending_carplay_foreground();
        }
    }

    fn apply_fresh_connect_focus(
        &mut self,
        intent: PrevConnectIntent,
        ctx: SessionConnectContext,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        let rev_hw = engine.hw_reverse_engaged();
        let frame = engine.frame();
        let kodo_launched =
            frame.screen == Screen::CarPlay || engine.is_pending_carplay_foreground();
        let kodo_allows_foreground = frame.awake
            && !rev_hw
            && !ctx.bt_pairing_active
            && !frame.pairing.session.is_active()
            && frame.confirm.active.is_none()
            && matches!(frame.lifecycle_op_visible, LifecycleOpState::Idle);
        let can_resume_dropped_active = intent.resume_on_reconnect
            && frame.screen == Screen::Home
            && frame.home_idx == HOME_STOP_CARPLAY
            && !frame.pairing.horizon.is_device_horizon_open();
        let can_foreground_new_or_explicit = !ctx.target_mismatch
            && (ctx.connect_kind.is_distinct_device() || intent.explicit_connect_requested)
            && !frame.pairing.horizon.is_device_horizon_open();
        let should_foreground = !intent.was_backgrounded
            && !ctx.target_mismatch
            && kodo_allows_foreground
            && (kodo_launched
                || frame.screen == Screen::CarPlayStandby
                || can_resume_dropped_active
                || can_foreground_new_or_explicit);
        let stealth_prewake_auto_launch = !frame.awake
            && frame.boot_auto_launch_armed
            && !intent.was_backgrounded
            && !ctx.target_mismatch
            && !rev_hw
            && !ctx.bt_pairing_active
            && !frame.pairing.session.is_active()
            && frame.confirm.active.is_none()
            && matches!(frame.lifecycle_op_visible, LifecycleOpState::Idle);

        if should_foreground {
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: ctx.clock.now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
            };
            Self::set_local_mode_screen_owner(modes, Entity::Controller);
            if frame.carplay.video_ready {
                self.pending_foreground_since_ms = None;
                engine.clear_pending_carplay_foreground();
                engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), ctx.clock.now_s);
            } else {
                self.pending_foreground_since_ms = Some(ctx.clock.now_ms);
                engine.arm_pending_carplay_foreground();
            }
            out.push_continuity(ContinuityCommand::RequestKeyframe);
            out.push_directive(DaemonDirective::StopNativeUsbAudio);
        } else if stealth_prewake_auto_launch {
            self.pending_foreground_since_ms = None;
            engine.clear_pending_carplay_foreground();
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: 0,
            };
            Self::set_local_mode_screen_owner(modes, Entity::Controller);
            out.push_continuity(ContinuityCommand::RequestKeyframe);
        } else if !rev_hw {
            self.pending_foreground_since_ms = None;
            engine.clear_pending_carplay_foreground();
            self.focus = CarPlayFocus::Backgrounded {
                pending_accessory_sync: false,
                reassert_until_ms: ctx.clock.now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
                explicit_connect: ctx.target_mismatch && intent.explicit_connect_requested,
            };
            Self::clear_local_controller_screen_borrow(modes);
            Self::set_local_mode_screen_owner(modes, Entity::Accessory);
            let req = ModeChangeRequest {
                screen: Some(take_anytime(Entity::Accessory)),
                ..Default::default()
            };
            out.push_continuity(ContinuityCommand::ChangeModes { request: req });
        } else if intent.was_backgrounded || ctx.target_mismatch {
            self.pending_foreground_since_ms = None;
            engine.clear_pending_carplay_foreground();
            self.focus = CarPlayFocus::Backgrounded {
                pending_accessory_sync: true,
                reassert_until_ms: 0,
                explicit_connect: ctx.target_mismatch && intent.explicit_connect_requested,
            };
            Self::clear_local_controller_screen_borrow(modes);
            Self::set_local_mode_screen_owner(modes, Entity::Accessory);
        } else {
            self.pending_foreground_since_ms = None;
            engine.clear_pending_carplay_foreground();
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: 0,
            };
        }
    }

    fn apply_mode_effects(
        &mut self,
        effects: &[ModeEffect],
        bt_pairing_active: bool,
        engine: &mut KodoEngine,
        now_s: f64,
        out: &mut FocusOutboxes<'_>,
    ) {
        for eff in effects {
            match eff {
                ModeEffect::FocusCarPlayScreen => {
                    if !engine.hw_reverse_engaged()
                        && !bt_pairing_active
                        && (!self.focus.is_backgrounded() || self.focus.is_borrowed_by_controller())
                    {
                        if self.pending_foreground_since_ms.is_some()
                            && !engine.frame().carplay.video_ready
                        {
                            out.push_continuity(ContinuityCommand::RequestKeyframe);
                        } else {
                            self.pending_foreground_since_ms = None;
                            engine.clear_pending_carplay_foreground();
                            engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), now_s);
                            out.push_continuity(ContinuityCommand::RequestKeyframe);
                        }
                    }
                }
                ModeEffect::RequestCarPlayKeyframe => {
                    out.push_continuity(ContinuityCommand::RequestKeyframe);
                }
                ModeEffect::ShowNativeScreen => {
                    if !engine.hw_reverse_engaged() && engine.frame().screen == Screen::CarPlay {
                        engine.handle_input(KodoInput::ToggleReturnFromCarPlay, now_s);
                    }
                }
                ModeEffect::ReturnToNativeHome => {
                    if !engine.hw_reverse_engaged() && engine.frame().screen == Screen::CarPlay {
                        engine.handle_input(KodoInput::GoScreen(Screen::Home), now_s);
                    }
                }
                ModeEffect::StopNativeAudio => {
                    out.push_directive(DaemonDirective::StopNativeUsbAudio);
                }
                ModeEffect::PauseNativeAudio => {
                    out.push_directive(DaemonDirective::PauseNativeUsbAudio);
                }
                ModeEffect::ResumeNativeAudio => {
                    out.push_directive(DaemonDirective::ResumeNativeUsbAudio);
                }
                // Handled explicitly at the dedicated Reverse, navigation, HUD, call-disconnect,
                // and non-echo Continuity command boundaries.
                ModeEffect::ShowReverseCamera
                | ModeEffect::CancelNativeNavigation
                | ModeEffect::ClearHudGuidance
                | ModeEffect::ClearActiveCall
                | ModeEffect::SendModeChange(_) => {}
            }
        }
    }
}
