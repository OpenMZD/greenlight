// SPDX-License-Identifier: GPL-3.0-or-later
//! Authoritative Layer-2 CarPlay screen-focus arbitration, pending first-IDR foreground hold,
//! remote `ModesChanged` borrow/unborrow tracking, and 1:1 Reverse CarPlay `Borrow`/`Unborrow`
//! pairing.

mod modes_sync;
mod session_sync;

pub(super) use session_sync::{ConnectKind, SessionConnectContext};

use super::buttons::DaemonDirective;
use super::push_bounded;
use greenlight_carplay::modes::ResourceTransfer;
use greenlight_carplay::{
    BorrowReason, CarPlayUiUrl, ContinuityCommand, Entity, ModeArbitrator, ModeChangeRequest,
    ModeTransferType, ResourceConstraint,
};
use greenlight_kodo::state::{KodoEngine, KodoInput, Screen};
use std::collections::VecDeque;

pub const CARPLAY_FOCUS_GRACE_MS: u64 = 1_500;
/// Safety upper bound (`ms`) while holding Greenlight's native screen crisp waiting for CarPlay's
/// first real H.264 IDR frame (`CarPlayVideoReady(true)`). Mirrors `CARPLAY_ENTER_HOLD_TIMEOUT_SECS`.
pub const PENDING_CARPLAY_VIDEO_TIMEOUT_MS: u64 = 4_000;

pub(super) const fn take_anytime(entity: Entity) -> ResourceTransfer {
    ResourceTransfer {
        transfer: ModeTransferType::Take,
        entity,
        reason: None,
        take_constraint: Some(ResourceConstraint::Anytime),
        borrow_constraint: Some(ResourceConstraint::Anytime),
    }
}

pub(super) const fn transient_transfer(
    transfer: ModeTransferType,
    entity: Entity,
) -> ResourceTransfer {
    ResourceTransfer {
        transfer,
        entity,
        reason: Some(BorrowReason::TransientUi),
        take_constraint: None,
        borrow_constraint: None,
    }
}

/// Authoritative Layer-2 CarPlay screen-focus state machine.
///
/// Replaces overlapping focus booleans so mutually exclusive states (e.g. simultaneously
/// foreground + backgrounded + borrowed) are impossible to represent at compile time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarPlayFocus {
    /// No active CarPlay session.
    Disconnected {
        /// True when the user explicitly backed out (or disconnected/forgot) so a same-phone
        /// reconnect stays quietly in the background without stealing focus.
        user_backgrounded: bool,
        /// True after an explicit user connect/pair action so the next arriving session enters
        /// foreground CarPlay immediately.
        explicit_connect: bool,
        /// True only when an active foreground CarPlay session dropped involuntarily so reconnect
        /// can resume CarPlay if the driver is still idle on Home Stop 0.
        resume_on_reconnect: bool,
    },
    /// Active CarPlay session owns the screen in foreground.
    Foreground {
        /// Monotonic grace deadline (`ms`) after sending `Take(Controller)` so stale in-flight
        /// `ModesChanged(Accessory)` snapshots cannot bounce a freshly focused CarPlay session
        /// back to Greenlight Home. Cleared immediately (`0`) once `ModesChanged` confirms
        /// permanent `Entity::Controller` ownership.
        entering_until_ms: u64,
    },
    /// Active CarPlay session is intentionally backgrounded on a native Greenlight screen.
    Backgrounded {
        /// True if a backgrounded session reconnected (or asserted permanent `Controller`
        /// ownership) while hardware Reverse was active; flushes `Take(Accessory)` on Reverse exit.
        pending_accessory_sync: bool,
        /// Monotonic throttle deadline (`ms`) preventing duplicate `Take(Accessory)` bursts.
        reassert_until_ms: u64,
        /// True when the user explicitly requested connecting/switching to a phone while another
        /// session was backgrounded so the incoming session foregrounds cleanly after disconnect.
        explicit_connect: bool,
    },
    /// Active CarPlay session transiently borrowed the screen (e.g. fresh Siri / incoming Phone
    /// Call) while the user was on a native screen; Unborrow restores `prev_screen` cleanly.
    BorrowedByController {
        prev_screen: Screen,
        was_backgrounded: bool,
    },
}

impl Default for CarPlayFocus {
    fn default() -> Self {
        Self::Disconnected {
            user_backgrounded: false,
            explicit_connect: false,
            resume_on_reconnect: false,
        }
    }
}

impl CarPlayFocus {
    pub const fn is_backgrounded(self) -> bool {
        matches!(
            self,
            Self::Disconnected {
                user_backgrounded: true,
                ..
            } | Self::Backgrounded { .. }
                | Self::BorrowedByController {
                    was_backgrounded: true,
                    ..
                }
        )
    }

    pub const fn is_borrowed_by_controller(self) -> bool {
        matches!(self, Self::BorrowedByController { .. })
    }

    pub const fn in_focus_grace(self, now_ms: u64) -> bool {
        matches!(self, Self::Foreground { entering_until_ms } if now_ms < entering_until_ms)
    }
}

/// Tracks whether the user explicitly backed out while an existing Controller phone call or Siri
/// session was already active, suppressing re-steals until that call/speech ends.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct BorrowSuppression {
    pub(super) call: bool,
    pub(super) speech: bool,
}

impl BorrowSuppression {
    pub(super) fn clear(&mut self) {
        self.call = false;
        self.speech = false;
    }
}

/// Last remote screen ownership snapshot reported by `cprxd` (`ContinuityEvent::ModesChanged`).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct RemoteScreenMirror {
    pub(super) owner: Option<Entity>,
    pub(super) borrowed: bool,
}

impl RemoteScreenMirror {
    pub(super) fn clear(&mut self) {
        self.owner = None;
        self.borrowed = false;
    }
}

/// Monotonic timestamps (`now_ms`, `now_s`) passed across focus/mode transitions.
#[derive(Debug, Clone, Copy)]
pub(super) struct FocusClock {
    pub(super) now_ms: u64,
    pub(super) now_s: f64,
}

/// Borrowed outbound command queues passed into [`CarPlayFocusController`] transitions.
pub(super) struct FocusOutboxes<'a> {
    pub(super) continuity: &'a mut VecDeque<ContinuityCommand>,
    pub(super) directives: &'a mut VecDeque<DaemonDirective>,
}

impl FocusOutboxes<'_> {
    pub(super) fn push_continuity(&mut self, cmd: ContinuityCommand) {
        push_bounded(self.continuity, cmd, "continuity");
    }

    pub(super) fn push_directive(&mut self, dir: DaemonDirective) {
        push_bounded(self.directives, dir, "directives");
    }
}

/// Owned CarPlay screen-focus & mode-arbitration controller.
#[derive(Debug, Default)]
pub(super) struct CarPlayFocusController {
    focus: CarPlayFocus,
    // Media selection is distinct from a temporary screen borrow or opening Maps.
    media_requested: bool,
    pending_controller_main_audio_until_ms: Option<u64>,
    pending_foreground_since_ms: Option<u64>,
    borrow_suppression: BorrowSuppression,
    remote_screen: RemoteScreenMirror,
    /// True iff Reverse entry sent a CarPlay `Borrow(Accessory)` so `Unborrow` is always paired
    /// 1-to-1 and never emitted to a backgrounded CarPlay session. (Never a Reverse state copy!)
    reverse_sent_carplay_borrow: bool,
}

impl CarPlayFocusController {
    pub(super) const fn focus(&self) -> CarPlayFocus {
        self.focus
    }

    pub(super) const fn is_backgrounded(&self) -> bool {
        self.focus.is_backgrounded()
    }

    pub(super) const fn is_pending_foreground(&self) -> bool {
        self.pending_foreground_since_ms.is_some()
    }

    pub(super) const fn has_backgrounded_explicit_connect(&self) -> bool {
        matches!(
            self.focus,
            CarPlayFocus::Backgrounded {
                explicit_connect: true,
                ..
            }
        )
    }

    pub(super) fn clear_pending_foreground(&mut self) {
        self.pending_foreground_since_ms = None;
    }

    pub(super) fn clear_remote_owner_on_continuity_drop(&mut self) {
        self.pending_foreground_since_ms = None;
        self.remote_screen.owner = None;
    }

    pub(super) fn arm_explicit_connect_focus(&mut self) {
        match &mut self.focus {
            CarPlayFocus::Disconnected {
                user_backgrounded,
                explicit_connect,
                ..
            } => {
                *user_backgrounded = false;
                *explicit_connect = true;
            }
            CarPlayFocus::Backgrounded {
                explicit_connect, ..
            } => {
                *explicit_connect = true;
            }
            CarPlayFocus::Foreground { .. } | CarPlayFocus::BorrowedByController { .. } => {}
        }
    }

    pub(super) fn disarm_backgrounded_explicit_connect(&mut self) {
        if let CarPlayFocus::Backgrounded {
            explicit_connect, ..
        } = &mut self.focus
        {
            *explicit_connect = false;
        }
    }

    pub(super) fn cancel_explicit_connect(&mut self) {
        match &mut self.focus {
            CarPlayFocus::Disconnected {
                user_backgrounded,
                explicit_connect,
                resume_on_reconnect,
            } => {
                *user_backgrounded = true;
                *explicit_connect = false;
                *resume_on_reconnect = false;
            }
            CarPlayFocus::Backgrounded {
                explicit_connect, ..
            } => {
                *explicit_connect = false;
            }
            CarPlayFocus::Foreground { .. } | CarPlayFocus::BorrowedByController { .. } => {
                self.focus = CarPlayFocus::Backgrounded {
                    pending_accessory_sync: false,
                    reassert_until_ms: 0,
                    explicit_connect: false,
                };
            }
        }
    }

    pub(super) fn mark_backgrounded_after_disconnect_intent(
        &mut self,
        carplay_connected: bool,
        keep_boot_armed_if_disconnected: bool,
    ) {
        if carplay_connected {
            self.focus = CarPlayFocus::Backgrounded {
                pending_accessory_sync: false,
                reassert_until_ms: 0,
                explicit_connect: false,
            };
        } else {
            let prev_bg = self.focus.is_backgrounded();
            self.focus = CarPlayFocus::Disconnected {
                user_backgrounded: if keep_boot_armed_if_disconnected {
                    prev_bg
                } else {
                    true
                },
                explicit_connect: false,
                resume_on_reconnect: false,
            };
        }
    }

    pub(super) fn reset_on_carplay_disconnect(&mut self) {
        self.borrow_suppression.clear();
        self.remote_screen.clear();
        self.reverse_sent_carplay_borrow = false;
    }

    fn set_local_mode_screen_owner(modes: &mut ModeArbitrator, entity: Entity) {
        let req = ModeChangeRequest {
            screen: Some(take_anytime(entity)),
            ..Default::default()
        };
        let _ = modes.apply_remote_mode_change(&req);
    }

    fn clear_local_controller_screen_borrow(modes: &mut ModeArbitrator) {
        for reason in [
            BorrowReason::TransientUi,
            BorrowReason::PhoneCall,
            BorrowReason::Speech,
        ] {
            let req = ModeChangeRequest {
                screen: Some(ResourceTransfer {
                    transfer: ModeTransferType::Unborrow,
                    entity: Entity::Controller,
                    reason: Some(reason),
                    take_constraint: None,
                    borrow_constraint: None,
                }),
                ..Default::default()
            };
            let _ = modes.apply_remote_mode_change(&req);
        }
    }

    fn reassert_accessory_screen_if_due(&mut self, now_ms: u64, out: &mut FocusOutboxes<'_>) {
        let CarPlayFocus::Backgrounded {
            reassert_until_ms, ..
        } = &mut self.focus
        else {
            return;
        };
        if now_ms < *reassert_until_ms {
            return;
        }
        *reassert_until_ms = now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS);
        let req = ModeChangeRequest {
            screen: Some(take_anytime(Entity::Accessory)),
            ..Default::default()
        };
        out.push_continuity(ContinuityCommand::ChangeModes { request: req });
    }

    fn normalize_accessory_sync_screen(screen: Screen) -> Screen {
        if screen == Screen::CarPlayStandby {
            Screen::Home
        } else {
            screen
        }
    }

    pub(super) fn resolve_pending_foreground_on_video_live(
        &mut self,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) -> bool {
        self.pending_foreground_since_ms = None;
        if engine.frame().screen == Screen::CarPlay {
            return true;
        }
        if engine.is_pending_carplay_foreground() && !engine.hw_reverse_engaged() {
            engine.clear_pending_carplay_foreground();
            engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), clock.now_s);
            if engine.frame().screen == Screen::CarPlay {
                return true;
            }
        }
        let cur_screen = engine.frame().screen;
        if modes.carplay_connected()
            && cur_screen != Screen::CarPlay
            && !engine.hw_reverse_engaged()
        {
            self.sync_local_screen_owner(
                Self::normalize_accessory_sync_screen(cur_screen),
                clock.now_ms,
                modes,
                engine,
                out,
            );
        }
        false
    }

    /// Reclaim permanent CarPlay Screen ownership from `Entity::Accessory` back to
    /// `Entity::Controller` (`Take Controller`, `RequestUi`, `RequestKeyframe`).
    ///
    /// iOS 15+ ignores a bare `ChangeModes(Take Controller)` after permanent `Take(Accessory)`;
    /// pairing it with `RequestUi` (`""` for default CarPlay dashboard or a target deep-link URL)
    /// wakes CarPlay Screen reliably without stealing `main_audio`.
    pub(super) fn push_reclaim_controller_screen(
        out: &mut FocusOutboxes<'_>,
        request_ui: Option<CarPlayUiUrl>,
    ) {
        let req = ModeChangeRequest {
            screen: Some(take_anytime(Entity::Controller)),
            ..Default::default()
        };
        out.push_continuity(ContinuityCommand::ChangeModes { request: req });
        let url = request_ui
            .as_ref()
            .map_or("", CarPlayUiUrl::as_url_str)
            .to_string();
        out.push_continuity(ContinuityCommand::RequestUi { url });
        out.push_continuity(ContinuityCommand::RequestKeyframe);
    }

    pub(super) fn sync_local_screen_owner(
        &mut self,
        screen: Screen,
        now_ms: u64,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        self.pending_foreground_since_ms = None;
        if screen == Screen::CarPlay {
            self.borrow_suppression.clear();
            engine.clear_pending_carplay_foreground();
            if !modes.carplay_connected() {
                self.focus = CarPlayFocus::default();
                return;
            }
            self.media_requested = true;
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
            };
            Self::set_local_mode_screen_owner(modes, Entity::Controller);
            Self::push_reclaim_controller_screen(out, None);
        } else if screen != Screen::Reverse && screen != Screen::CarPlayStandby {
            engine.clear_pending_carplay_foreground();
            self.borrow_suppression.call = modes.phone_call_owner() == Some(Entity::Controller);
            self.borrow_suppression.speech =
                modes.speech_state().map(|s| s.entity) == Some(Entity::Controller);
            engine.disarm_boot_auto_launch();
            if !modes.carplay_connected() {
                self.focus = CarPlayFocus::Disconnected {
                    user_backgrounded: true,
                    explicit_connect: false,
                    resume_on_reconnect: false,
                };
                return;
            }
            self.focus = CarPlayFocus::Backgrounded {
                pending_accessory_sync: false,
                reassert_until_ms: now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
                explicit_connect: false,
            };
            Self::clear_local_controller_screen_borrow(modes);
            Self::set_local_mode_screen_owner(modes, Entity::Accessory);
            let req = ModeChangeRequest {
                screen: Some(take_anytime(Entity::Accessory)),
                ..Default::default()
            };
            out.push_continuity(ContinuityCommand::ChangeModes { request: req });
        } else {
            engine.clear_pending_carplay_foreground();
        }
    }

    pub(super) fn on_wake_from_sleep(
        &mut self,
        now_ms: u64,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        if !modes.carplay_connected() || engine.hw_reverse_engaged() {
            return;
        }
        let screen = engine.frame().screen;
        let pending_fg = engine.is_pending_carplay_foreground();
        if screen == Screen::CarPlay || pending_fg {
            self.borrow_suppression.clear();
            let ios_already_controller = self.remote_screen.owner == Some(Entity::Controller);
            self.focus = CarPlayFocus::Foreground {
                entering_until_ms: now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS),
            };
            Self::set_local_mode_screen_owner(modes, Entity::Controller);
            if screen == Screen::CarPlay && engine.frame().carplay.video_ready {
                self.pending_foreground_since_ms = None;
                engine.clear_pending_carplay_foreground();
            } else {
                self.pending_foreground_since_ms = Some(now_ms);
            }
            if !ios_already_controller {
                Self::push_reclaim_controller_screen(out, None);
            } else {
                out.push_continuity(ContinuityCommand::RequestKeyframe);
            }
            out.push_directive(DaemonDirective::StopNativeUsbAudio);
        } else if matches!(self.focus, CarPlayFocus::Foreground { .. }) {
            self.sync_local_screen_owner(
                Self::normalize_accessory_sync_screen(screen),
                now_ms,
                modes,
                engine,
                out,
            );
        }
    }

    pub(super) fn focus_carplay(
        &mut self,
        request_ui: Option<CarPlayUiUrl>,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        self.pending_foreground_since_ms = None;
        self.borrow_suppression.clear();
        if !modes.carplay_connected() {
            engine.clear_pending_carplay_foreground();
            self.focus = CarPlayFocus::Disconnected {
                user_backgrounded: false,
                explicit_connect: true,
                resume_on_reconnect: false,
            };
            engine.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), clock.now_s);
            return;
        }
        self.media_requested |= !matches!(request_ui, Some(CarPlayUiUrl::Maps));
        let target_grace_until = clock.now_ms.saturating_add(CARPLAY_FOCUS_GRACE_MS);
        if request_ui.is_none()
            && matches!(
                self.focus,
                CarPlayFocus::Foreground { entering_until_ms } if entering_until_ms == target_grace_until
            )
            && modes.screen_owner() == Entity::Controller
            && engine.frame().screen == Screen::CarPlay
        {
            return;
        }
        self.focus = CarPlayFocus::Foreground {
            entering_until_ms: target_grace_until,
        };
        Self::set_local_mode_screen_owner(modes, Entity::Controller);
        Self::push_reclaim_controller_screen(out, request_ui);
        out.push_directive(DaemonDirective::StopNativeUsbAudio);
        engine.clear_pending_carplay_foreground();
        engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), clock.now_s);
    }

    pub(super) fn tick_pending_foreground(
        &mut self,
        clock: FocusClock,
        modes: &mut ModeArbitrator,
        engine: &mut KodoEngine,
        out: &mut FocusOutboxes<'_>,
    ) {
        let Some(armed_ms) = self.pending_foreground_since_ms else {
            return;
        };
        let timed_out = clock.now_ms.saturating_sub(armed_ms) >= PENDING_CARPLAY_VIDEO_TIMEOUT_MS;
        let waiting_on_dark_cp_idr =
            engine.frame().screen == Screen::CarPlay && !engine.frame().carplay.video_ready;
        let kodo_disarmed = !engine.is_pending_carplay_foreground() && !waiting_on_dark_cp_idr;
        if !(timed_out || kodo_disarmed) {
            return;
        }
        self.pending_foreground_since_ms = None;
        engine.clear_pending_carplay_foreground();
        if !modes.carplay_connected() || engine.hw_reverse_engaged() {
            return;
        }
        if timed_out && (engine.frame().screen != Screen::CarPlay || waiting_on_dark_cp_idr) {
            gl_warn!(
                "CARPLAY_PENDING_FG_TIMEOUT: no first IDR after {} ms — keeping native screen",
                PENDING_CARPLAY_VIDEO_TIMEOUT_MS
            );
            engine.dismiss_boot_veil_if_active(true);
            if matches!(
                engine.frame().screen,
                Screen::CarPlayStandby | Screen::CarPlay
            ) {
                engine.handle_input(KodoInput::GoScreen(Screen::Home), clock.now_s);
            }
        }
        let cur_screen = engine.frame().screen;
        if cur_screen != Screen::CarPlay && cur_screen != Screen::CarPlayStandby {
            self.sync_local_screen_owner(cur_screen, clock.now_ms, modes, engine, out);
        }
    }
}
