// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed Continuity IPC link state ([`ContinuityLinkState`]) and CarPlay DMABUF video drop
//! watchdog ([`CarPlayVideoWatchdog`]).
//!
//! Replaces 6 intersecting booleans (`continuity_hid_peer`, `continuity_boot_synced`,
//! `continuity_session_active`, `suppress_stale_video_until_session`, `prev_video_live`,
//! `video_drop_since_ms`) with two exhaustive state machines.

pub const VIDEO_DISCONNECT_GRACE_MS: u64 = 750;

/// Exclusive connection & session state for `/run/cprxd/control.sock`.
///
/// Makes invalid combinations (such as `session_active && !connected` or
/// `boot_synced && !connected`) unrepresentable at compile time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ContinuityLinkState {
    #[default]
    Disconnected,
    Connected {
        boot_synced: bool,
    },
    SessionActive {
        boot_synced: bool,
    },
}

impl ContinuityLinkState {
    #[inline]
    pub(super) const fn is_connected(self) -> bool {
        !matches!(self, Self::Disconnected)
    }

    #[inline]
    pub(super) const fn is_boot_synced(self) -> bool {
        matches!(
            self,
            Self::Connected { boot_synced: true } | Self::SessionActive { boot_synced: true }
        )
    }

    #[inline]
    pub(super) const fn is_session_active(self) -> bool {
        matches!(self, Self::SessionActive { .. })
    }

    pub(super) fn mark_connected_and_synced(&mut self) {
        *self = match *self {
            Self::SessionActive { .. } => Self::SessionActive { boot_synced: true },
            Self::Disconnected | Self::Connected { .. } => Self::Connected { boot_synced: true },
        };
    }

    pub(super) fn mark_disconnected(&mut self) {
        *self = Self::Disconnected;
    }

    /// Record a `ContinuityEvent::SessionState { connected, .. }` observation (which also implies
    /// a live Continuity peer connection while preserving `boot_synced`).
    pub(super) fn on_session_state(&mut self, session_connected: bool) {
        let boot_synced = self.is_boot_synced();
        *self = if session_connected {
            Self::SessionActive { boot_synced }
        } else {
            Self::Connected { boot_synced }
        };
    }

    /// Tear down only the local session flag while preserving peer connectivity/sync state.
    pub(super) fn clear_session_local(&mut self) {
        if let Self::SessionActive { boot_synced } = *self {
            *self = Self::Connected { boot_synced };
        }
    }
}

/// Outcome of observing a CarPlay DMABUF video stream readiness update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VideoWatchdogStep {
    /// Suppressed or unchanged with video not live; no action needed.
    NoOp,
    /// Video remained live; caller should still resolve any pending CarPlay foreground arming.
    RemainedLive,
    /// Video transitioned from non-live -> live.
    BecameLive,
    /// Video transitioned from live -> non-live (grace timer armed if appropriate).
    BecameInactive,
}

/// Exclusive state machine for CarPlay DMABUF video stream observation and disconnect grace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum CarPlayVideoWatchdog {
    #[default]
    Idle,
    /// Ignore stale post-teardown / pairing-window DMABUF frames until a fresh `SessionState(true)`
    /// arrives (or video drops while Continuity is disconnected).
    SuppressingStaleUntilSession,
    /// Live CarPlay video stream is currently flowing.
    Live,
    /// Video stream dropped while no Continuity session was active; disconnects CarPlay once
    /// `VIDEO_DISCONNECT_GRACE_MS` elapses without recovery.
    DroppedGrace { since_ms: u64 },
}

impl CarPlayVideoWatchdog {
    pub(super) fn suppress_stale(&mut self) {
        *self = Self::SuppressingStaleUntilSession;
    }

    pub(super) fn clear_suppression(&mut self) {
        if matches!(*self, Self::SuppressingStaleUntilSession) {
            *self = Self::Idle;
        }
    }

    pub(super) fn observe(
        &mut self,
        video_live: bool,
        now_ms: u64,
        link: ContinuityLinkState,
        was_modes_connected: bool,
    ) -> VideoWatchdogStep {
        match *self {
            Self::SuppressingStaleUntilSession => {
                if !video_live && !link.is_connected() {
                    *self = Self::Idle;
                }
                VideoWatchdogStep::NoOp
            }
            Self::Live => {
                if video_live {
                    VideoWatchdogStep::RemainedLive
                } else {
                    *self = if !link.is_session_active() && was_modes_connected {
                        Self::DroppedGrace { since_ms: now_ms }
                    } else {
                        Self::Idle
                    };
                    VideoWatchdogStep::BecameInactive
                }
            }
            Self::Idle | Self::DroppedGrace { .. } => {
                if video_live {
                    *self = Self::Live;
                    VideoWatchdogStep::BecameLive
                } else {
                    VideoWatchdogStep::NoOp
                }
            }
        }
    }

    /// Advance the video-drop disconnect grace timer. Returns `true` iff the grace window expired
    /// without a live Continuity session and the caller should mark CarPlay disconnected.
    pub(super) fn tick_expired(&mut self, now_ms: u64, link: ContinuityLinkState) -> bool {
        if let Self::DroppedGrace { since_ms } = *self
            && now_ms.saturating_sub(since_ms) >= VIDEO_DISCONNECT_GRACE_MS
        {
            *self = Self::Idle;
            return !link.is_session_active();
        }
        false
    }
}
