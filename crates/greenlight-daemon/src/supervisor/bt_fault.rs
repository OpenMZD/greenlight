// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-2 Bluetooth fault classification, ownership, and non-sticky transient error handling.
//!
//! Separates genuine persistent Bluetooth hardware/service faults (e.g. missing `hci0`, D-Bus
//! service down, or worker unavailable) from transient pairing-attempt failures (e.g. BlueZ
//! `org.bluez.Error.Busy` during a concurrent 5.12 s BR/EDR HCI page, `Error.InProgress`, or
//! `dbus timeout`). Because Layer-1 `mzdd` computes `bt_ready = (availability == Ready &&
//! fault.is_none())`, transient pairing faults arrive on the wire with `bt_ready == false` on
//! `mzd-kit <= 0.4.6` as well as potentially `bt_ready == true` on future releases; both forms are
//! classified consistently:
//! - Persistent hardware faults surface loudly via `KodoInput::CarPlayFault(Some(...))` whenever
//!   CarPlay is not actively running, and clear automatically on recovery or HAL disconnect.
//! - Transient pairing errors abort pairing UI cleanly with a concise bounded status notice
//!   instead of painting Home `"CarPlay Unavailable"`, and suppress repeated stale re-emissions of
//!   `mzdd`'s latched fault string across subsequent device/cancel snapshots.
//! - Active CarPlay sessions are never clobbered by Bluetooth faults; if a persistent hardware
//!   fault remains unresolved when CarPlay disconnects, it surfaces immediately on disconnect.
//! - Healthy Bluetooth snapshots only emit `KodoInput::CarPlayFault(None)` when Bluetooth owned
//!   the active `CarPlayFault`, preserving any unrelated CarPlay/Wi-Fi/MFi fault.

use crate::pairing::BtFaultAction;
use greenlight_kodo::state::{KodoEngine, KodoInput, Screen, StackStr, StandbyMode};

/// Semantic fault class for a non-empty Layer-1 `HalEvent::Bluetooth.fault` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BtFaultKind {
    /// Missing adapter, unavailable D-Bus daemon, transport drop, or worker failure.
    PersistentHardware,
    /// Transient pairing-start/discoverable failure (for example `org.bluez.Error.Busy`).
    TransientPairing,
}

/// Classify a Layer-1 `HalEvent::Bluetooth` fault into transient pairing error vs persistent
/// hardware/service fault, handling BOTH current `mzdd` wire semantics (`bt_ready == false`
/// whenever `fault.is_some()`) and forward-compatible `bt_ready == true` transient faults.
pub(super) fn classify_bt_fault(bt_ready: bool, raw: &str) -> BtFaultKind {
    if bt_ready {
        return BtFaultKind::TransientPairing;
    }
    let lower = raw.trim().to_ascii_lowercase();
    let is_service_or_adapter_down = lower.contains("serviceunknown")
        || lower.contains("namehasnoowner")
        || lower.contains(".spawn.")
        || lower.contains("no bluez adapter");
    if is_service_or_adapter_down {
        return BtFaultKind::PersistentHardware;
    }
    if lower.contains("org.bluez.error.")
        || lower.starts_with("dbus error ")
        || lower == "dbus timeout"
        || lower.contains("error.busy")
        || lower.contains("inprogress")
        || lower.contains("in progress")
        || lower.contains("powered off")
    {
        BtFaultKind::TransientPairing
    } else {
        BtFaultKind::PersistentHardware
    }
}

/// Owned fault-mirroring directive returned by [`BtFaultTracker::evaluate`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct OwnedBtFaultAction {
    pub(super) clear_carplay_fault: bool,
    pub(super) set_persistent_fault: Option<String>,
    pub(super) transient_pairing_notice: Option<String>,
}

impl OwnedBtFaultAction {
    pub(super) fn as_borrowed(&self) -> BtFaultAction<'_> {
        BtFaultAction {
            clear_carplay_fault: self.clear_carplay_fault,
            set_persistent_fault: self.set_persistent_fault.as_deref(),
            transient_pairing_notice: self.transient_pairing_notice.as_deref(),
        }
    }
}

/// Inputs for [`BtFaultTracker::evaluate`].
#[derive(Clone, Copy)]
pub(super) struct BtFaultEvalInput<'a> {
    pub(super) bt_ready: bool,
    pub(super) raw_fault: Option<&'a str>,
    pub(super) pairing_was_active: bool,
    pub(super) carplay_live: bool,
    pub(super) in_pre_ack_grace: bool,
}

/// Translate raw Layer-1 BlueZ/D-Bus pairing errors into concise, driver-facing status notices.
pub(super) fn format_transient_pairing_notice(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(':').trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("error.busy")
        || lower.contains("inprogress")
        || lower.contains("in progress")
        || lower == "dbus timeout"
    {
        return "Bluetooth busy, try pairing again".to_string();
    }
    if lower.contains("powered off") {
        return "Bluetooth radio off, try pairing again".to_string();
    }
    if lower.starts_with("dbus error ")
        || lower.contains("org.bluez.error.")
        || lower.contains("org.freedesktop.dbus.")
    {
        return "Bluetooth pairing failed, try again".to_string();
    }
    if trimmed.is_empty() {
        "Bluetooth pairing failed, try again".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Stateful Bluetooth fault policy owned by [`super::bt_pairing::BtPairingSync`].
#[derive(Debug, Default)]
pub(super) struct BtFaultTracker {
    /// Persistent BT hardware fault currently published into Kodo's `CarPlayFault` slot.
    published_hw_fault: Option<String>,
    /// Unresolved persistent BT hardware fault, kept even while shielded by an active CarPlay
    /// session so it surfaces if CarPlay disconnects before recovery.
    active_hw_fault: Option<String>,
    /// Transient pairing error already handled/dismissed so repeated `mzdd` snapshots carrying the
    /// same latched fault string do not re-fire notices.
    acknowledged_transient_fault: Option<String>,
    /// Latched transient fault string observed prior to a new `StartPairing` command; ignored
    /// strictly while `in_pre_ack_grace` so an in-flight pre-command `HalEvent::Bluetooth` cannot
    /// abort a retry before `mzdd` processes `CmdBtStartPairing` and emits `fault: None`.
    stale_fault_before_start: Option<String>,
    /// Last CarPlay-live flag observed via [`Self::sync_carplay_live`].
    last_carplay_live: bool,
}

impl BtFaultTracker {
    /// Filter out an in-flight pre-command stale transient fault strictly during
    /// `in_pre_ack_grace`, so back-to-back pairing retries are not killed before `mzdd` clears its
    /// previous latch. Persistent hardware faults are never suppressed.
    pub(super) fn effective_fault<'a>(
        &self,
        bt_ready: bool,
        raw_fault: Option<&'a str>,
        in_pre_ack_grace: bool,
    ) -> Option<&'a str> {
        let norm = raw_fault.map(str::trim).filter(|s| !s.is_empty())?;
        if in_pre_ack_grace
            && classify_bt_fault(bt_ready, norm) == BtFaultKind::TransientPairing
            && self.stale_fault_before_start.as_deref() == Some(norm)
        {
            return None;
        }
        Some(norm)
    }

    pub(super) fn on_start_pairing(&mut self, engine: &mut KodoEngine, elapsed_s: f64) {
        self.stale_fault_before_start = self.acknowledged_transient_fault.clone();
        self.acknowledged_transient_fault = None;
        self.active_hw_fault = None;
        if self.published_hw_fault.take().is_some() {
            engine.handle_input(KodoInput::CarPlayFault(None), elapsed_s);
        }
    }

    pub(super) fn on_cancel_pairing(&mut self, engine: &mut KodoEngine, elapsed_s: f64) {
        self.stale_fault_before_start = None;
        if self.active_hw_fault.is_none() && self.published_hw_fault.take().is_some() {
            engine.handle_input(KodoInput::CarPlayFault(None), elapsed_s);
        }
    }

    pub(super) fn on_retry_carplay(&mut self) {
        // Kodo already cleared `bt.carplay_fault = None` before emitting `RetryCarPlay`.
        self.published_hw_fault = None;
        self.active_hw_fault = None;
        self.stale_fault_before_start = None;
    }

    pub(super) fn reset_on_hal_disconnect(&mut self, engine: &mut KodoEngine, elapsed_s: f64) {
        self.active_hw_fault = None;
        self.acknowledged_transient_fault = None;
        self.stale_fault_before_start = None;
        if self.published_hw_fault.take().is_some() {
            engine.handle_input(KodoInput::CarPlayFault(None), elapsed_s);
        }
    }

    pub(super) fn sync_carplay_live(
        &mut self,
        carplay_live: bool,
        engine: &mut KodoEngine,
        elapsed_s: f64,
    ) {
        if carplay_live == self.last_carplay_live {
            return;
        }
        self.last_carplay_live = carplay_live;
        if carplay_live {
            // Kodo clears `bt.carplay_fault` when CarPlay becomes live; keep `active_hw_fault`
            // retained in case CarPlay disconnects while BlueZ hardware is still down.
            self.published_hw_fault = None;
        } else if let Some(hw_fault) = self.active_hw_fault.clone() {
            self.published_hw_fault = Some(hw_fault.clone());
            engine.handle_input(
                KodoInput::CarPlayFault(Some(StackStr::from_str_trunc(&hw_fault))),
                elapsed_s,
            );
        }
    }

    /// Evaluate a `HalEvent::Bluetooth` snapshot and compute the exact Kodo fault update.
    pub(super) fn evaluate(
        &mut self,
        inp: BtFaultEvalInput<'_>,
        engine: &KodoEngine,
    ) -> OwnedBtFaultAction {
        self.last_carplay_live = inp.carplay_live;
        let norm_raw = inp.raw_fault.map(str::trim).filter(|s| !s.is_empty());
        if norm_raw.is_none() {
            self.stale_fault_before_start = None;
            self.active_hw_fault = None;
            self.acknowledged_transient_fault = None;
            return OwnedBtFaultAction {
                clear_carplay_fault: self.published_hw_fault.take().is_some(),
                ..Default::default()
            };
        }

        let Some(fault) = self.effective_fault(inp.bt_ready, norm_raw, inp.in_pre_ack_grace) else {
            return OwnedBtFaultAction::default();
        };
        // A distinct fault string or post-grace fault supersedes any pre-start latch.
        self.stale_fault_before_start = None;

        match classify_bt_fault(inp.bt_ready, fault) {
            BtFaultKind::PersistentHardware => {
                self.evaluate_persistent_hw_fault(fault, inp, engine)
            }
            BtFaultKind::TransientPairing => {
                self.evaluate_transient_pairing_fault(fault, inp, engine)
            }
        }
    }

    fn evaluate_persistent_hw_fault(
        &mut self,
        fault: &str,
        inp: BtFaultEvalInput<'_>,
        engine: &KodoEngine,
    ) -> OwnedBtFaultAction {
        self.acknowledged_transient_fault = None;
        self.active_hw_fault = Some(fault.to_string());
        if inp.carplay_live {
            self.published_hw_fault = None;
            let notice =
                (inp.pairing_was_active || is_kodo_pairing_ui_open(engine)).then(String::new);
            return OwnedBtFaultAction {
                transient_pairing_notice: notice,
                ..Default::default()
            };
        }
        let needs_publish = self.published_hw_fault.as_deref() != Some(fault)
            || is_kodo_pairing_ui_open(engine)
            || engine.frame().carplay.fault_reason.is_empty();
        if needs_publish {
            self.published_hw_fault = Some(fault.to_string());
            OwnedBtFaultAction {
                set_persistent_fault: Some(fault.to_string()),
                ..Default::default()
            }
        } else {
            OwnedBtFaultAction::default()
        }
    }

    fn evaluate_transient_pairing_fault(
        &mut self,
        fault: &str,
        inp: BtFaultEvalInput<'_>,
        engine: &KodoEngine,
    ) -> OwnedBtFaultAction {
        self.active_hw_fault = None;
        let clear_carplay_fault = self.published_hw_fault.take().is_some();
        let is_fresh = self.acknowledged_transient_fault.as_deref() != Some(fault);
        let pairing_ui_open = is_kodo_pairing_ui_open(engine);
        let should_surface = (inp.pairing_was_active && is_fresh) || pairing_ui_open;
        self.acknowledged_transient_fault = Some(fault.to_string());
        if !should_surface {
            return OwnedBtFaultAction {
                clear_carplay_fault,
                ..Default::default()
            };
        }
        let notice = if inp.carplay_live {
            String::new()
        } else {
            format_transient_pairing_notice(fault)
        };
        OwnedBtFaultAction {
            clear_carplay_fault,
            set_persistent_fault: None,
            transient_pairing_notice: Some(notice),
        }
    }

    /// Fallback notice when `HalEvent::BtPairingEnded { reason: Fault }` arrives while Kodo's
    /// pairing UI is still open (for example out-of-order relative to `HalEvent::Bluetooth` or
    /// when a retry failed with the exact same latched fault string before `fault: None` arrived).
    pub(super) fn fallback_notice_on_pairing_ended_fault(&mut self) -> String {
        let raw = self
            .stale_fault_before_start
            .take()
            .or_else(|| self.acknowledged_transient_fault.clone());
        match raw {
            Some(r) => {
                self.acknowledged_transient_fault = Some(r.clone());
                format_transient_pairing_notice(&r)
            }
            None => "Bluetooth pairing failed, try again".to_string(),
        }
    }
}

pub(super) fn is_kodo_pairing_ui_open(engine: &KodoEngine) -> bool {
    let f = engine.frame();
    f.pairing.horizon.is_pairing_open()
        || (f.screen == Screen::CarPlayStandby
            && f.pairing.standby_mode == StandbyMode::Pairing
            && f.pairing.session.is_active())
}
