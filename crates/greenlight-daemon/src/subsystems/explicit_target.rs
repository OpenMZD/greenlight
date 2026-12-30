// SPDX-License-Identifier: GPL-3.0-or-later
//! Multi-phone explicit connect targeting and normalized CarPlay device tracking.
//!
//! Ensures that during a 2-phone switch or newly bonded pairing handoff, a previously
//! disconnected or competing phone reconnecting over mDNS cannot hijack foreground focus.

/// Hard upper bound (`ms`) for a targeted explicit connect (`ConnectPairedDevice` / `new_phone_paired`).
pub const EXPLICIT_CONNECT_TARGET_TIMEOUT_MS: u64 = 20_000;

/// Normalize a Bluetooth / CarPlay device display name for cross-subsystem comparison
/// (trims whitespace, folds Unicode curly apostrophes `’`/`‘` to ASCII `'`, lowercases).
pub fn normalize_device_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let norm: String = trimmed
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
            other => other,
        })
        .collect::<String>()
        .to_lowercase();
    (!norm.is_empty()).then_some(norm)
}

/// Request payload for explicit CarPlay session connect / 2-phone hot-swap.
#[derive(Debug, Clone, Default)]
pub struct ConnectCarPlayRequest {
    pub target_bt_mac: Option<String>,
    pub target_device_name: Option<String>,
    pub active_bt_mac_to_preempt: Option<String>,
    pub force_local_teardown: bool,
}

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

/// Relationship between a candidate Bluetooth phone and an in-flight connect/handoff target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingTargetState {
    None,
    MatchesDevice,
    OtherDevice,
}

/// Scope of a `ForgetDevice` operation relative to any active or connecting CarPlay session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetCarPlayScope {
    /// Forgotten phone is the active live CarPlay session: tear down local session and reset
    /// focus/reconnect policy.
    ActiveSession,
    /// Forgotten phone is not live in CarPlay, but is the target of an in-flight connect or
    /// post-bond handoff: cancel pending connect state without disturbing any unrelated session.
    PendingConnect,
    /// Forgotten phone is unrelated to any active or connecting CarPlay session: forward
    /// `ForgetDevice` to `cprxd` without disturbing live CarPlay or pending connects.
    Unrelated,
}

/// Classification of an incoming `ContinuityEvent::SessionState { connected: true }` relative to
/// any currently active Continuity session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnectedSessionUpdate {
    /// No Continuity session was active; this is a fresh connect edge.
    FreshConnect,
    /// The same live session enriched or repeated its metadata (for example `bt_mac: None -> Some`
    /// after encrypted `disableBluetooth` verifies the peer MAC).
    SameSessionRefresh,
    /// A different phone or different transport (`WiredUsb` <-> `Wireless`) replaced the active
    /// session without an intervening `SessionState { connected: false }`.
    DistinctSession,
}

/// Authoritative identity of the currently connected Continuity CarPlay session.
///
/// Couples transport (`ActiveCarPlayTransport`) and normalized per-session display name under one
/// private owner so disconnect/teardown always clears both atomically and in-session identity
/// enrichment (`bt_mac: None -> Some(mac)`) stays strictly monotonic.
#[derive(Debug, Default)]
pub(super) struct ActiveSessionIdentity {
    transport: ActiveCarPlayTransport,
    device_name_norm: Option<String>,
}

impl ActiveSessionIdentity {
    #[inline]
    pub(super) const fn transport(&self) -> &ActiveCarPlayTransport {
        &self.transport
    }

    pub(super) fn clear(&mut self) {
        self.transport = ActiveCarPlayTransport::None;
        self.device_name_norm = None;
    }

    /// Classify an incoming `SessionState { connected: true }` against the active session.
    pub(super) fn classify_incoming(
        &self,
        was_session_active: bool,
        wireless: bool,
        valid_wireless_mac: Option<&str>,
        incoming_name: Option<&str>,
    ) -> ConnectedSessionUpdate {
        if !was_session_active || matches!(self.transport, ActiveCarPlayTransport::None) {
            return ConnectedSessionUpdate::FreshConnect;
        }
        let next_name_norm = incoming_name.and_then(normalize_device_name);
        match (&self.transport, wireless) {
            (ActiveCarPlayTransport::WiredUsb, false) => {
                if let (Some(prev), Some(next)) =
                    (self.device_name_norm.as_deref(), next_name_norm.as_deref())
                    && prev != next
                {
                    ConnectedSessionUpdate::DistinctSession
                } else {
                    ConnectedSessionUpdate::SameSessionRefresh
                }
            }
            (ActiveCarPlayTransport::Wireless { bt_mac: prev_mac }, true) => {
                match (prev_mac.as_deref(), valid_wireless_mac) {
                    (Some(prev), Some(next)) => {
                        if prev.eq_ignore_ascii_case(next) {
                            ConnectedSessionUpdate::SameSessionRefresh
                        } else {
                            ConnectedSessionUpdate::DistinctSession
                        }
                    }
                    _ => {
                        if let (Some(prev), Some(next)) =
                            (self.device_name_norm.as_deref(), next_name_norm.as_deref())
                            && prev != next
                        {
                            ConnectedSessionUpdate::DistinctSession
                        } else {
                            ConnectedSessionUpdate::SameSessionRefresh
                        }
                    }
                }
            }
            // WiredUsb <-> Wireless transport switch without an intervening disconnect.
            _ => ConnectedSessionUpdate::DistinctSession,
        }
    }

    /// Replace active session identity for a fresh or distinct-device connect.
    pub(super) fn set_new(
        &mut self,
        wireless: bool,
        valid_wireless_mac: Option<String>,
        incoming_name: Option<&str>,
    ) {
        self.transport = if wireless {
            ActiveCarPlayTransport::Wireless {
                bt_mac: valid_wireless_mac,
            }
        } else {
            ActiveCarPlayTransport::WiredUsb
        };
        self.device_name_norm = incoming_name.and_then(normalize_device_name);
    }

    /// Monotonically enrich/refresh the active session's identity without downgrading a
    /// verified `bt_mac: Some(..)` to `None` or erasing a known session display name.
    /// Returns `true` when any tracked identity field actually changed.
    pub(super) fn enrich_same_session(
        &mut self,
        valid_wireless_mac: Option<String>,
        incoming_name: Option<&str>,
    ) -> bool {
        let mut changed = false;
        if let ActiveCarPlayTransport::Wireless { bt_mac } = &mut self.transport
            && let Some(new_mac) = valid_wireless_mac
            && bt_mac
                .as_deref()
                .is_none_or(|prev| !prev.eq_ignore_ascii_case(&new_mac))
        {
            *bt_mac = Some(new_mac);
            changed = true;
        }
        if let Some(next_norm) = incoming_name.and_then(normalize_device_name)
            && self.device_name_norm.as_deref() != Some(next_norm.as_str())
        {
            self.device_name_norm = Some(next_norm);
            changed = true;
        }
        changed
    }
}

/// Target binding for an explicit user connect (`ConnectPairedDevice` or newly bonded phone) so
/// a previously disconnected / other phone reconnecting over mDNS cannot hijack foreground focus.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExplicitConnectTarget {
    bt_mac: Option<String>,
    excluded_bt_mac: Option<String>,
    device_name_norm: Option<String>,
    excluded_device_name_norm: Option<String>,
    expires_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetMatch {
    NoTarget,
    MatchedTarget,
    AllowedUnverified,
    WrongPhone,
}

/// Result of matching and recording an incoming `SessionState { connected: true }` device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct IncomingDeviceEval {
    pub(super) target_match: TargetMatch,
    pub(super) distinct_device: bool,
}

/// Owned tracker for explicit multi-phone target binding and last connected CarPlay device identity.
#[derive(Debug, Default)]
pub(super) struct ExplicitTargetTracker {
    target: Option<ExplicitConnectTarget>,
    last_device: Option<String>,
    last_bt_mac: Option<String>,
}

impl ExplicitTargetTracker {
    pub(super) fn last_device(&self) -> Option<&str> {
        self.last_device.as_deref()
    }

    pub(super) fn clear_target(&mut self) {
        self.target = None;
    }

    pub(super) fn matches_mac(&self, bt_mac: &str) -> bool {
        self.target.as_ref().is_some_and(|t| {
            t.bt_mac
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case(bt_mac))
        })
    }

    pub(super) fn relation_to_device(
        &self,
        bt_mac: &str,
        device_name: Option<&str>,
    ) -> PendingTargetState {
        let Some(ref target) = self.target else {
            return PendingTargetState::None;
        };
        if let Some(target_mac) = target.bt_mac.as_deref() {
            return if target_mac.eq_ignore_ascii_case(bt_mac) {
                PendingTargetState::MatchesDevice
            } else {
                PendingTargetState::OtherDevice
            };
        }
        if let (Some(expected), Some(cand)) = (
            target.device_name_norm.as_deref(),
            device_name.and_then(normalize_device_name).as_deref(),
        ) {
            return if expected == cand {
                PendingTargetState::MatchesDevice
            } else {
                PendingTargetState::OtherDevice
            };
        }
        PendingTargetState::OtherDevice
    }

    pub(super) fn arm_target(
        &mut self,
        bt_mac: Option<String>,
        device_name: Option<String>,
        now_ms: u64,
    ) {
        let target_mac = bt_mac
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        let excluded_bt_mac = self
            .last_bt_mac
            .as_deref()
            .filter(|prev| {
                target_mac
                    .as_deref()
                    .is_none_or(|t| !t.eq_ignore_ascii_case(prev))
            })
            .map(str::to_string);
        let target_norm = device_name.as_deref().and_then(normalize_device_name);
        let excluded_norm = self
            .last_device
            .as_deref()
            .and_then(normalize_device_name)
            .filter(|prev| target_norm.as_deref() != Some(prev.as_str()));
        self.target = Some(ExplicitConnectTarget {
            bt_mac: target_mac,
            excluded_bt_mac,
            device_name_norm: target_norm,
            excluded_device_name_norm: excluded_norm,
            expires_at_ms: now_ms.saturating_add(EXPLICIT_CONNECT_TARGET_TIMEOUT_MS),
        });
    }

    pub(super) fn tick_expire(&mut self, now_ms: u64) {
        if let Some(ref target) = self.target
            && now_ms >= target.expires_at_ms
        {
            self.target = None;
        }
    }

    /// Evaluate an incoming connected CarPlay device against any active explicit connect target,
    /// log target mismatches, clear satisfied targets, and update last connected identity.
    pub(super) fn evaluate_and_record_incoming(
        &mut self,
        incoming_name: Option<&str>,
        incoming_bt_mac: Option<&str>,
        wired_usb: bool,
        now_ms: u64,
    ) -> IncomingDeviceEval {
        let target_match = self.evaluate_target(incoming_name, incoming_bt_mac, now_ms);
        match target_match {
            TargetMatch::WrongPhone => {
                let expected = self
                    .target
                    .as_ref()
                    .and_then(|t| t.device_name_norm.as_deref().or(t.bt_mac.as_deref()))
                    .unwrap_or("<target>");
                gl_warn!(
                    "CARPLAY_TARGET_MISMATCH: incoming='{}' bt_mac={} expected='{}', keeping backgrounded",
                    incoming_name.unwrap_or("<unnamed>"),
                    incoming_bt_mac.unwrap_or("<none>"),
                    expected
                );
            }
            TargetMatch::MatchedTarget | TargetMatch::AllowedUnverified => {
                self.target = None;
            }
            TargetMatch::NoTarget => {}
        }

        let incoming_trimmed = incoming_name.map(str::trim).filter(|s| !s.is_empty());
        let name_differs = match (self.last_device.as_deref(), incoming_trimmed) {
            (Some(prev), Some(inc)) => normalize_device_name(prev) != normalize_device_name(inc),
            _ => false,
        };
        let mac_differs = match (self.last_bt_mac.as_deref(), incoming_bt_mac) {
            (Some(prev), Some(inc)) => !prev.eq_ignore_ascii_case(inc),
            _ => false,
        };
        let same_authoritative_mac = match (self.last_bt_mac.as_deref(), incoming_bt_mac) {
            (Some(prev), Some(inc)) => prev.eq_ignore_ascii_case(inc),
            _ => false,
        };
        let distinct_device = if same_authoritative_mac {
            false
        } else {
            mac_differs || name_differs
        };

        if let Some(trimmed) = incoming_trimmed {
            self.last_device = Some(trimmed.to_string());
        }
        if wired_usb {
            self.last_bt_mac = None;
        } else if let Some(mac) = incoming_bt_mac {
            self.last_bt_mac = Some(mac.to_string());
        } else if distinct_device {
            // New wireless phone arrived before `disableBluetooth` verified its MAC; clear the
            // previous session's stale MAC so later enrichment compares cleanly.
            self.last_bt_mac = None;
        }

        IncomingDeviceEval {
            target_match,
            distinct_device,
        }
    }

    /// Record an in-session identity refresh (`bt_mac: None -> Some(mac)` or updated display name)
    /// without re-running destructive fresh-connect matching. Returns `true` iff a still-armed
    /// explicit target just matched the newly verified Bluetooth MAC.
    pub(super) fn record_session_identity_refresh(
        &mut self,
        incoming_name: Option<&str>,
        incoming_bt_mac: Option<&str>,
        now_ms: u64,
    ) -> bool {
        if let Some(trimmed) = incoming_name.map(str::trim).filter(|s| !s.is_empty()) {
            self.last_device = Some(trimmed.to_string());
        }
        if let Some(mac) = incoming_bt_mac {
            self.last_bt_mac = Some(mac.to_string());
        }
        self.tick_expire(now_ms);
        if let Some(mac) = incoming_bt_mac
            && self.matches_mac(mac)
        {
            self.target = None;
            return true;
        }
        false
    }

    fn evaluate_target(
        &mut self,
        incoming_name: Option<&str>,
        incoming_bt_mac: Option<&str>,
        now_ms: u64,
    ) -> TargetMatch {
        self.tick_expire(now_ms);
        let Some(ref target) = self.target else {
            return TargetMatch::NoTarget;
        };
        if let (Some(expected_mac), Some(inc_mac)) = (target.bt_mac.as_deref(), incoming_bt_mac) {
            return if expected_mac.eq_ignore_ascii_case(inc_mac) {
                TargetMatch::MatchedTarget
            } else {
                TargetMatch::WrongPhone
            };
        }
        if let (Some(excl_mac), Some(inc_mac)) =
            (target.excluded_bt_mac.as_deref(), incoming_bt_mac)
            && excl_mac.eq_ignore_ascii_case(inc_mac)
        {
            return TargetMatch::WrongPhone;
        }
        let inc_norm = incoming_name.and_then(normalize_device_name);
        if let (Some(excl), Some(inc)) = (
            target.excluded_device_name_norm.as_deref(),
            inc_norm.as_deref(),
        ) && inc == excl
        {
            return TargetMatch::WrongPhone;
        }
        if let (Some(expected), Some(inc)) =
            (target.device_name_norm.as_deref(), inc_norm.as_deref())
        {
            if inc == expected {
                return TargetMatch::MatchedTarget;
            }
            return TargetMatch::WrongPhone;
        }
        TargetMatch::AllowedUnverified
    }
}
