// SPDX-License-Identifier: GPL-3.0-or-later
//! Authoritative CarPlay session transport identity and monotonic `session_id` epoch guard.
//!
//! Uses `cprxd`'s required per-process monotonic `session_id: u64` (`>= 1` for active sessions,
//! `0` for idle/no-session attach replay) as the single source of truth for `SameSessionRefresh`
//! vs `DistinctSession` classification and stale teardown/disconnect rejection.

/// Active CarPlay session transport and wireless peer Bluetooth MAC reported by `cprxd`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ActiveCarPlayTransport {
    #[default]
    None,
    /// Wired USB CarPlay (`SessionState { connected: true, wireless: false }`).
    WiredUsb,
    /// Wireless CarPlay (`SessionState { connected: true, wireless: true, bt_mac }`).
    Wireless { bt_mac: Option<String> },
}

impl ActiveCarPlayTransport {
    #[inline]
    pub fn wireless_bt_mac(&self) -> Option<&str> {
        match self {
            Self::Wireless { bt_mac } => bt_mac.as_deref(),
            Self::None | Self::WiredUsb => None,
        }
    }

    #[inline]
    pub const fn is_wired_usb(&self) -> bool {
        matches!(self, Self::WiredUsb)
    }
}

/// Classification of an incoming `ContinuityEvent::SessionState { connected: true }` relative to
/// any currently active Continuity session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnectedSessionUpdate {
    /// No Continuity session was active; this is a fresh connect edge.
    FreshConnect,
    /// The same live `session_id` enriched or repeated its metadata (for example
    /// `bt_mac: None -> Some` after encrypted `disableBluetooth` verifies the peer MAC).
    SameSessionRefresh,
    /// A strictly newer `session_id` replaced the active session without an intervening
    /// `SessionState { connected: false }`.
    DistinctSession,
}

/// Authoritative transport identity and monotonic session-epoch guard for the Continuity session.
///
/// Couples transport (`ActiveCarPlayTransport`) and per-connection monotonic `session_id` state
/// under one private owner so disconnect/teardown always updates them atomically, dying in-flight
/// events are rejected loudly, and in-session MAC enrichment stays strictly monotonic.
#[derive(Debug, Default)]
pub(super) struct ActiveSessionIdentity {
    transport: ActiveCarPlayTransport,
    /// Monotonic non-zero `cprxd` session ID of the currently live session (`>= 1`).
    active_session_id: Option<u64>,
    /// Highest non-zero `session_id` observed on the current `/run/cprxd/control.sock` connection
    /// (reset on Unix disconnect, reconnect, or `ContinuityEvent::Hello` because a restarted
    /// `cprxd` restarts its counter at 1).
    latest_seen_session_id: Option<u64>,
    /// Session ID captured during `force_local_carplay_teardown()` or pairing-window rejection
    /// (cleared on matching `SessionState(false)`, on a strictly newer `session_id`, or on EOF).
    tearing_down_session_id: Option<u64>,
}

impl ActiveSessionIdentity {
    #[inline]
    pub(super) const fn transport(&self) -> &ActiveCarPlayTransport {
        &self.transport
    }

    #[inline]
    pub(super) const fn active_session_id(&self) -> Option<u64> {
        self.active_session_id
    }

    #[inline]
    pub(super) const fn latest_seen_session_id(&self) -> Option<u64> {
        self.latest_seen_session_id
    }

    #[inline]
    pub(super) const fn tearing_down_session_id(&self) -> Option<u64> {
        self.tearing_down_session_id
    }

    /// Returns `true` when any per-connection session or monotonic `session_id` epoch state is
    /// currently tracked (`active`, `latest_seen`, `tearing_down`, or non-`None` transport).
    #[inline]
    pub(super) const fn has_epoch_state(&self) -> bool {
        self.active_session_id.is_some()
            || self.latest_seen_session_id.is_some()
            || self.tearing_down_session_id.is_some()
            || !matches!(self.transport, ActiveCarPlayTransport::None)
    }

    /// Clear currently active session metadata while preserving monotonic `latest_seen_session_id`
    /// and any in-progress `tearing_down_session_id` guard on the current `control.sock` link.
    pub(super) fn clear_active(&mut self) {
        self.transport = ActiveCarPlayTransport::None;
        self.active_session_id = None;
    }

    /// Capture the active session's monotonic ID into `tearing_down_session_id` during local
    /// teardown (`force_local_carplay_teardown`) so dying in-flight events cannot reconnect.
    pub(super) fn begin_local_teardown(&mut self) {
        if let Some(id) = self.active_session_id.take() {
            self.tearing_down_session_id =
                Some(self.tearing_down_session_id.map_or(id, |prev| prev.max(id)));
            self.latest_seen_session_id =
                Some(self.latest_seen_session_id.map_or(id, |prev| prev.max(id)));
        }
        self.transport = ActiveCarPlayTransport::None;
    }

    /// Mark an incoming session rejected during active Bluetooth pairing as tearing down so
    /// subsequent in-flight refreshes from that dying session do not fire redundant disconnects.
    pub(super) fn mark_rejected_session_tearing_down(&mut self, session_id: u64) {
        debug_assert!(session_id > 0);
        self.tearing_down_session_id = Some(
            self.tearing_down_session_id
                .map_or(session_id, |prev| prev.max(session_id)),
        );
        self.latest_seen_session_id = Some(
            self.latest_seen_session_id
                .map_or(session_id, |prev| prev.max(session_id)),
        );
        self.clear_active();
    }

    /// Reset all active and monotonic per-connection state on `/run/cprxd/control.sock` EOF,
    /// reconnect, or `ContinuityEvent::Hello` so a restarted `cprxd` starting back at
    /// `session_id = 1` connects cleanly.
    pub(super) fn reset_epoch(&mut self) {
        self.transport = ActiveCarPlayTransport::None;
        self.active_session_id = None;
        self.latest_seen_session_id = None;
        self.tearing_down_session_id = None;
    }

    /// Return `true` when an incoming `SessionState { connected: true, session_id }` has an
    /// invalid zero ID or belongs to a locally torn-down, already-disconnected, or superseded
    /// session and MUST be ignored loudly.
    pub(super) fn is_stale_connected(&self, session_id: u64) -> bool {
        if session_id == 0 {
            return true;
        }
        if self
            .tearing_down_session_id
            .is_some_and(|td| session_id <= td)
        {
            return true;
        }
        if self
            .latest_seen_session_id
            .is_some_and(|lat| session_id < lat)
        {
            return true;
        }
        // Once a session_id has already been observed on this control.sock link and is no longer
        // active (for example after completing SessionState(false)), the same monotonic ID can
        // never validly reconnect.
        self.active_session_id != Some(session_id)
            && self
                .latest_seen_session_id
                .is_some_and(|lat| session_id <= lat)
    }

    /// Return `true` when an incoming `SessionState { connected: false, session_id }` belongs to
    /// an already-superseded session strictly older than the active or latest observed session.
    ///
    /// Idle attach replays (`connected: false, session_id: 0`) are permitted when no session has
    /// been observed yet on the current `control.sock` link, and ignored loudly if a live or
    /// tearing-down session (`>= 1`) already exists.
    pub(super) fn is_stale_disconnected(&self, session_id: u64) -> bool {
        self.active_session_id.is_some_and(|act| session_id < act)
            || self
                .latest_seen_session_id
                .is_some_and(|lat| session_id < lat)
    }

    /// Finalize a non-stale `SessionState { connected: false, session_id }`, clearing any matching
    /// (or superseded) `tearing_down_session_id` while advancing `latest_seen_session_id`.
    pub(super) fn finish_disconnect(&mut self, session_id: u64) {
        if session_id > 0 {
            self.latest_seen_session_id = Some(
                self.latest_seen_session_id
                    .map_or(session_id, |lat| lat.max(session_id)),
            );
            if self
                .tearing_down_session_id
                .is_some_and(|td| session_id >= td)
            {
                self.tearing_down_session_id = None;
            }
        }
        self.clear_active();
    }

    /// Authoritatively classify an incoming non-stale `SessionState { connected: true, session_id }`
    /// strictly by monotonic `session_id` (`==` -> `SameSessionRefresh`, `>` -> `DistinctSession`).
    pub(super) fn classify_incoming(
        &self,
        was_session_active: bool,
        incoming_session_id: u64,
    ) -> ConnectedSessionUpdate {
        if !was_session_active || self.active_session_id.is_none() {
            return ConnectedSessionUpdate::FreshConnect;
        }
        // Stale `incoming_session_id < active_id` is rejected earlier by `is_stale_connected()`.
        if self.active_session_id == Some(incoming_session_id) {
            ConnectedSessionUpdate::SameSessionRefresh
        } else {
            ConnectedSessionUpdate::DistinctSession
        }
    }

    /// Replace active session identity for a fresh or distinct-session connect.
    pub(super) fn set_new(
        &mut self,
        session_id: u64,
        wireless: bool,
        valid_wireless_mac: Option<String>,
    ) {
        debug_assert!(session_id > 0);
        self.transport = if wireless {
            ActiveCarPlayTransport::Wireless {
                bt_mac: valid_wireless_mac,
            }
        } else {
            ActiveCarPlayTransport::WiredUsb
        };
        self.active_session_id = Some(session_id);
        self.latest_seen_session_id = Some(
            self.latest_seen_session_id
                .map_or(session_id, |lat| lat.max(session_id)),
        );
        if self
            .tearing_down_session_id
            .is_some_and(|td| session_id > td)
        {
            self.tearing_down_session_id = None;
        }
    }

    /// Monotonically enrich/refresh the active session's wireless Bluetooth MAC without
    /// downgrading a verified `bt_mac: Some(..)` to `None`.
    /// Returns `true` when the tracked wireless MAC actually changed.
    pub(super) fn enrich_same_session(&mut self, valid_wireless_mac: Option<String>) -> bool {
        if let ActiveCarPlayTransport::Wireless { bt_mac } = &mut self.transport
            && let Some(new_mac) = valid_wireless_mac
            && bt_mac
                .as_deref()
                .is_none_or(|prev| !prev.eq_ignore_ascii_case(&new_mac))
        {
            *bt_mac = Some(new_mac);
            return true;
        }
        false
    }
}
