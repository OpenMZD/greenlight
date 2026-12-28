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

/// Target binding for an explicit user connect (`ConnectPairedDevice` or newly bonded phone) so
/// a previously disconnected / other phone reconnecting over mDNS cannot hijack foreground focus.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExplicitConnectTarget {
    bt_mac: Option<String>,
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

/// Owned tracker for explicit multi-phone target binding and last connected CarPlay device name.
#[derive(Debug, Default)]
pub(super) struct ExplicitTargetTracker {
    target: Option<ExplicitConnectTarget>,
    last_device: Option<String>,
}

impl ExplicitTargetTracker {
    pub(super) fn last_device(&self) -> Option<&str> {
        self.last_device.as_deref()
    }

    pub(super) fn has_target(&self) -> bool {
        self.target.is_some()
    }

    pub(super) fn clear_target(&mut self) {
        self.target = None;
    }

    pub(super) fn arm_target(
        &mut self,
        bt_mac: Option<String>,
        device_name: Option<String>,
        now_ms: u64,
    ) {
        let target_norm = device_name.as_deref().and_then(normalize_device_name);
        let excluded_norm = self
            .last_device
            .as_deref()
            .and_then(normalize_device_name)
            .filter(|prev| target_norm.as_deref() != Some(prev.as_str()));
        self.target = Some(ExplicitConnectTarget {
            bt_mac,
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
    /// log target mismatches, clear satisfied targets, and update `last_device`.
    pub(super) fn evaluate_and_record_incoming(
        &mut self,
        incoming_name: Option<&str>,
        now_ms: u64,
    ) -> IncomingDeviceEval {
        let target_match = self.evaluate_target(incoming_name, now_ms);
        match target_match {
            TargetMatch::WrongPhone => {
                let expected = self
                    .target
                    .as_ref()
                    .and_then(|t| t.device_name_norm.as_deref().or(t.bt_mac.as_deref()))
                    .unwrap_or("<target>");
                gl_warn!(
                    "CARPLAY_TARGET_MISMATCH: incoming='{}' expected='{}' — keeping backgrounded",
                    incoming_name.unwrap_or("<unnamed>"),
                    expected
                );
            }
            TargetMatch::MatchedTarget | TargetMatch::AllowedUnverified => {
                self.target = None;
            }
            TargetMatch::NoTarget => {}
        }

        let mut distinct_device = false;
        if let Some(trimmed) = incoming_name.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(ref prev) = self.last_device
                && normalize_device_name(prev) != normalize_device_name(trimmed)
            {
                distinct_device = true;
            }
            self.last_device = Some(trimmed.to_string());
        }

        IncomingDeviceEval {
            target_match,
            distinct_device,
        }
    }

    fn evaluate_target(&mut self, incoming_name: Option<&str>, now_ms: u64) -> TargetMatch {
        self.tick_expire(now_ms);
        let Some(ref target) = self.target else {
            return TargetMatch::NoTarget;
        };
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
