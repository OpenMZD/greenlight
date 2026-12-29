// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth paired-device cache hydration, CarPlay MAC resolution, and pairing/bond state sync.

use super::FrameClock;
use crate::guest_storage::{CachedPairedDevice, MAX_CACHED_PAIRED_DEVICES};
use crate::pairing::{BtEventSnapshot, apply_bt_event_to_kodo};
use crate::subsystems::{
    ActiveCarPlayTransport, ForgetCarPlayScope, GuestSubsystems, PendingTargetState,
    normalize_device_name,
};
use greenlight_kodo::state::{KodoEngine, PairedDeviceUi, StackStr};
use mzd_protocol::{BluetoothDevice, BtPairingEndReason, HalCommand};
use std::time::{Duration, Instant};

/// Bounded grace while `mzdd` enables BlueZ `Powered -> Pairable -> Discoverable` (up to <= 3 s
/// retries before `mzdd` emits `discoverable=true` or `fault=Some(...)`), plus post-cancel grace.
pub(super) const PAIRING_ACK_GRACE: Duration = Duration::from_secs(4);

/// Returns `true` when an early non-ready or faulted empty `HalEvent::Bluetooth` snapshot should
/// preserve Frame-0 hydrated paired phones until BlueZ reports `bt_ready == true && fault.is_none()`.
#[inline]
pub(super) fn should_preserve_hydrated_bt_cache(
    hydrating_from_cache: bool,
    devices: &[BluetoothDevice],
    discoverable: bool,
    bt_ready: bool,
    fault: Option<&str>,
) -> bool {
    hydrating_from_cache && devices.is_empty() && !discoverable && (!bt_ready || fault.is_some())
}

/// Returns `true` when a `HalEvent::Bluetooth` snapshot is authoritative enough to update
/// persisted `cached_paired_devices` in `$MZD_GUEST_DIR/settings.json`.
#[inline]
pub(super) const fn should_sync_bt_disk_cache(
    bt_ready: bool,
    fault: Option<&str>,
    devices: &[BluetoothDevice],
) -> bool {
    fault.is_none() && (bt_ready || !devices.is_empty())
}

pub(super) fn cached_paired_devices_to_ui(cached: &[CachedPairedDevice]) -> Vec<PairedDeviceUi> {
    cached
        .iter()
        .take(MAX_CACHED_PAIRED_DEVICES)
        .map(|d| PairedDeviceUi::new(&d.name, false, false))
        .collect()
}

pub(super) fn cached_paired_devices_to_macs(cached: &[CachedPairedDevice]) -> Vec<StackStr<18>> {
    cached
        .iter()
        .take(MAX_CACHED_PAIRED_DEVICES)
        .map(|d| StackStr::from_str_trunc(d.address.trim()))
        .collect()
}

pub(super) fn cached_paired_devices_to_bt(cached: &[CachedPairedDevice]) -> Vec<BluetoothDevice> {
    cached
        .iter()
        .take(MAX_CACHED_PAIRED_DEVICES)
        .filter(|d| !d.address.is_empty())
        .map(|d| BluetoothDevice {
            address: d.address.clone(),
            name: d.name.clone(),
            connected: false,
            connecting: false,
        })
        .collect()
}

/// Priority hints for promoting the primary wireless phone to `cached_paired_devices[0]`.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CachedPrimaryHint<'a> {
    pub preferred_mac: Option<&'a str>,
    pub preferred_name: Option<&'a str>,
    pub fallback_mac: Option<&'a str>,
    pub fallback_name: Option<&'a str>,
}

fn find_cached_device_pos(
    out: &[CachedPairedDevice],
    mac: Option<&str>,
    name: Option<&str>,
) -> Option<usize> {
    if let Some(m) = mac.map(str::trim).filter(|s| !s.is_empty())
        && out.iter().any(|d| !d.address.is_empty())
    {
        return out.iter().position(|d| d.address.eq_ignore_ascii_case(m));
    }
    let target_norm = name.and_then(normalize_device_name)?;
    out.iter()
        .position(|d| normalize_device_name(&d.name).as_deref() == Some(target_norm.as_str()))
}

/// Convert live BlueZ `BluetoothDevice` list into compact `CachedPairedDevice` entries, placing the
/// sticky wireless primary (or active/previously cached primary) phone first so next boot shows
/// the right phone from Frame 0.
pub(super) fn bt_devices_to_cached(
    devices: &[BluetoothDevice],
    hint: CachedPrimaryHint<'_>,
) -> Vec<CachedPairedDevice> {
    let mut out: Vec<CachedPairedDevice> = devices
        .iter()
        .take(MAX_CACHED_PAIRED_DEVICES)
        .filter(|d| !d.name.trim().is_empty())
        .map(|d| CachedPairedDevice {
            name: d.name.trim().to_string(),
            address: d.address.trim().to_ascii_uppercase(),
        })
        .collect();
    let priority_pos = find_cached_device_pos(&out, hint.preferred_mac, hint.preferred_name)
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.connected || d.connecting)
                .and_then(|d| {
                    find_cached_device_pos(&out, Some(d.address.as_str()), Some(d.name.as_str()))
                })
        })
        .or_else(|| find_cached_device_pos(&out, hint.fallback_mac, hint.fallback_name));
    if let Some(pos) = priority_pos
        && pos > 0
    {
        let primary = out.remove(pos);
        out.insert(0, primary);
    }
    out
}

pub(super) fn connected_bt_mac(devices: &[BluetoothDevice]) -> Option<String> {
    devices
        .iter()
        .find(|d| d.connected)
        .map(|d| d.address.clone())
}

/// Resolve the active CarPlay phone's Bluetooth MAC even when iOS has turned off its Bluetooth
/// ACL during live wireless CarPlay (`disableBluetooth`), strictly excluding `exclude_mac`.
pub(super) fn resolve_active_carplay_bt_mac(
    devices: &[BluetoothDevice],
    tracked_mac: Option<&str>,
    live_device_name: Option<&str>,
    exclude_mac: Option<&str>,
) -> Option<String> {
    let not_excluded = |mac: &str| exclude_mac.is_none_or(|ex| !mac.eq_ignore_ascii_case(ex));

    if let Some(live_norm) = live_device_name.and_then(normalize_device_name) {
        if let Some(mac) = tracked_mac.filter(|m| !m.is_empty() && not_excluded(m))
            && let Some(dev) = devices.iter().find(|d| {
                d.address.eq_ignore_ascii_case(mac)
                    && normalize_device_name(&d.name).as_deref() == Some(live_norm.as_str())
            })
        {
            return Some(dev.address.clone());
        }
        if let Some(dev) = devices.iter().find(|d| {
            not_excluded(&d.address)
                && normalize_device_name(&d.name).as_deref() == Some(live_norm.as_str())
        }) {
            return Some(dev.address.clone());
        }
    }

    if let Some(mac) = tracked_mac.filter(|m| !m.is_empty() && not_excluded(m))
        && (devices.is_empty() || devices.iter().any(|d| d.address.eq_ignore_ascii_case(mac)))
    {
        return Some(mac.to_string());
    }

    if let Some(dev) = devices
        .iter()
        .find(|d| d.connected && not_excluded(&d.address))
    {
        return Some(dev.address.clone());
    }

    if exclude_mac.is_some() {
        let mut others = devices.iter().filter(|d| not_excluded(&d.address));
        if let (Some(sole), None) = (others.next(), others.next()) {
            return Some(sole.address.clone());
        }
    }

    None
}

/// Resolve the Bluetooth MAC for a newly live CarPlay session, returning `None` for wired USB
/// CarPlay and preferring the authoritative wireless `bt_mac` over name/BT-ACL heuristics.
pub(super) fn resolve_live_session_bt_mac(
    transport: &ActiveCarPlayTransport,
    devices: &[BluetoothDevice],
    tracked_mac: Option<&str>,
    live_device_name: Option<&str>,
) -> Option<String> {
    if transport.is_wired_usb() {
        return None;
    }
    transport
        .wireless_bt_mac()
        .map(str::to_string)
        .or_else(|| resolve_active_carplay_bt_mac(devices, tracked_mac, live_device_name, None))
}

/// Returns `true` when forgetting `addr` removes the last remaining paired Bluetooth phone.
pub(super) fn is_forgetting_last_bt_device(devices: &[BluetoothDevice], addr: &str) -> bool {
    !devices
        .iter()
        .any(|d| !d.address.eq_ignore_ascii_case(addr))
}

/// Snapshot of any currently active CarPlay session used to decide whether forgetting a Bluetooth
/// phone should tear down CarPlay or leave an unrelated phone's session uninterrupted.
#[derive(Clone, Copy)]
pub(super) struct ActiveCarPlaySessionSnapshot<'a> {
    pub(super) session_live: bool,
    pub(super) video_live: bool,
    pub(super) transport: &'a ActiveCarPlayTransport,
    pub(super) last_active_mac: Option<&'a str>,
    pub(super) device_name: Option<&'a str>,
}

/// Inputs for [`plan_forget_paired_device`].
#[derive(Clone, Copy)]
pub(super) struct ForgetDeviceMatchInput<'a> {
    pub(super) addr: &'a str,
    pub(super) name: &'a str,
    pub(super) dev_bt_connected: bool,
    pub(super) forgetting_last: bool,
    pub(super) active_session: ActiveCarPlaySessionSnapshot<'a>,
    pub(super) active_connect_mac: Option<&'a str>,
    pub(super) explicit_target: PendingTargetState,
    pub(super) pairing_handoff: PendingTargetState,
    pub(super) devices: &'a [BluetoothDevice],
}

/// Mutually exclusive Continuity command chosen for a `ForgetPairedDevice` action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ForgetContinuityPlan {
    ClearPairings { force_local_teardown: bool },
    ForgetDevice(ForgetCarPlayScope),
}

/// Complete, side-effect-free supervisor plan for forgetting a paired Bluetooth phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ForgetDevicePlan {
    pub(super) scope: ForgetCarPlayScope,
    pub(super) continuity: ForgetContinuityPlan,
    pub(super) clear_active_connect_mac: bool,
    pub(super) clear_last_active_carplay_mac: bool,
    pub(super) teardown_local_video: bool,
}

/// Determine whether forgetting `inp.addr` affects an active CarPlay session, cancels an
/// in-flight connect for that phone, or is completely unrelated to another phone's session.
pub(super) fn plan_forget_paired_device(inp: ForgetDeviceMatchInput<'_>) -> ForgetDevicePlan {
    let scope = classify_forget_device_scope(inp);
    let clear_active_connect_mac = inp
        .active_connect_mac
        .is_some_and(|m| m.eq_ignore_ascii_case(inp.addr));
    let clear_last_active_carplay_mac = scope == ForgetCarPlayScope::ActiveSession
        || inp
            .active_session
            .last_active_mac
            .is_some_and(|m| m.eq_ignore_ascii_case(inp.addr));
    let teardown_local_video = scope == ForgetCarPlayScope::ActiveSession
        && (inp.active_session.video_live || inp.active_session.session_live);
    let continuity = match scope {
        ForgetCarPlayScope::ActiveSession if inp.forgetting_last => {
            ForgetContinuityPlan::ClearPairings {
                force_local_teardown: inp.active_session.session_live,
            }
        }
        ForgetCarPlayScope::PendingConnect | ForgetCarPlayScope::Unrelated
            if inp.forgetting_last && !inp.active_session.session_live =>
        {
            ForgetContinuityPlan::ClearPairings {
                force_local_teardown: false,
            }
        }
        other => ForgetContinuityPlan::ForgetDevice(other),
    };
    ForgetDevicePlan {
        scope,
        continuity,
        clear_active_connect_mac,
        clear_last_active_carplay_mac,
        teardown_local_video,
    }
}

fn matches_active_wireless_carplay(inp: ForgetDeviceMatchInput<'_>) -> bool {
    let sess = inp.active_session;
    if !sess.session_live || sess.transport.is_wired_usb() {
        return false;
    }
    if let Some(active_mac) = sess.transport.wireless_bt_mac() {
        return active_mac.eq_ignore_ascii_case(inp.addr);
    }
    if let Some(live_norm) = sess.device_name.and_then(normalize_device_name) {
        let target_matches_name =
            normalize_device_name(inp.name).as_deref() == Some(live_norm.as_str());
        if target_matches_name {
            let tracked_is_other_known_device = sess.last_active_mac.is_some_and(|m| {
                !m.eq_ignore_ascii_case(inp.addr)
                    && inp
                        .devices
                        .iter()
                        .any(|d| d.address.eq_ignore_ascii_case(m))
            });
            return !tracked_is_other_known_device;
        }
        let other_matches_name = inp.devices.iter().any(|d| {
            !d.address.eq_ignore_ascii_case(inp.addr)
                && normalize_device_name(&d.name).as_deref() == Some(live_norm.as_str())
        });
        if other_matches_name {
            return false;
        }
    }
    if let Some(tracked_mac) = sess.last_active_mac.filter(|m| !m.is_empty()) {
        return tracked_mac.eq_ignore_ascii_case(inp.addr);
    }
    if inp.forgetting_last
        && (matches!(sess.transport, ActiveCarPlayTransport::Wireless { .. })
            || sess.device_name.is_none())
    {
        return true;
    }
    inp.dev_bt_connected
        && !inp
            .devices
            .iter()
            .any(|d| !d.address.eq_ignore_ascii_case(inp.addr) && d.connected)
}

fn classify_forget_device_scope(inp: ForgetDeviceMatchInput<'_>) -> ForgetCarPlayScope {
    if matches_active_wireless_carplay(inp) {
        return ForgetCarPlayScope::ActiveSession;
    }
    let matches_active_connect = inp
        .active_connect_mac
        .is_some_and(|m| m.eq_ignore_ascii_case(inp.addr));
    let matches_pending = matches_active_connect
        || inp.explicit_target == PendingTargetState::MatchesDevice
        || inp.pairing_handoff == PendingTargetState::MatchesDevice;
    if matches_pending {
        return ForgetCarPlayScope::PendingConnect;
    }
    let other_pending = inp.active_connect_mac.is_some()
        || inp.explicit_target == PendingTargetState::OtherDevice
        || inp.pairing_handoff == PendingTargetState::OtherDevice;
    if !inp.active_session.session_live && !other_pending && inp.dev_bt_connected {
        return ForgetCarPlayScope::PendingConnect;
    }
    ForgetCarPlayScope::Unrelated
}

/// Snapshot of one `HalEvent::Bluetooth` frame fed into [`BtPairingSync::on_bt_event`].
#[derive(Clone, Copy)]
pub(super) struct BtEventInput<'a> {
    pub(super) adapter_name: &'a str,
    pub(super) discoverable: bool,
    pub(super) remaining_s: u16,
    pub(super) devices: &'a [BluetoothDevice],
    pub(super) fault: Option<&'a str>,
}

/// Authoritative Layer-1 `HalEvent::BtDeviceBonded` (`0x0023`) payload fed into
/// [`BtPairingSync::on_device_bonded`].
#[derive(Clone, Copy)]
pub(super) struct BtDeviceBondedInput<'a> {
    pub(super) mac: &'a str,
    pub(super) name: &'a str,
    pub(super) connected: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct BtBondedOutcome {
    pub(super) paired_mac: Option<String>,
    pub(super) paired_name: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PairingCancelKind {
    #[default]
    None,
    Manual,
    LocalExpired,
}

/// Synchronizes Layer-1 `HalEvent::Bluetooth` discoverability plus authoritative
/// `HalEvent::BtDeviceBonded` (`0x0023`) / `HalEvent::BtPairingEnded` (`0x0024`) edges
/// with `GuestSubsystems` (`PAIR_COEX_1` + deferred `SetRadioCoex` flush) and `KodoEngine`.
#[derive(Debug, Default)]
pub(super) struct BtPairingSync {
    requested_at: Option<Instant>,
    cancel_grace_until: Option<Instant>,
    last_adapter_name: String,
    last_discoverable: bool,
    cancel_kind: PairingCancelKind,
}

impl BtPairingSync {
    pub(super) fn on_start_pairing(&mut self, now: Instant) {
        self.requested_at = Some(now);
        self.cancel_grace_until = None;
        self.last_discoverable = false;
        self.cancel_kind = PairingCancelKind::None;
    }

    fn in_pre_ack_grace(&self, now: Instant, subsys: &GuestSubsystems) -> bool {
        !self.last_discoverable
            && subsys.is_bt_pairing_active()
            && self
                .requested_at
                .is_some_and(|t| now.saturating_duration_since(t) < PAIRING_ACK_GRACE)
    }

    pub(super) fn on_cancel_pairing(&mut self, expired: bool, now: Instant) {
        self.requested_at = None;
        self.cancel_grace_until = Some(now + PAIRING_ACK_GRACE);
        self.cancel_kind = if expired {
            PairingCancelKind::LocalExpired
        } else {
            PairingCancelKind::Manual
        };
    }

    pub(super) fn reset_on_hal_disconnect(&mut self) {
        self.requested_at = None;
        self.cancel_grace_until = None;
        self.last_discoverable = false;
        self.cancel_kind = PairingCancelKind::None;
    }

    pub(super) fn on_bt_event(
        &mut self,
        ev: BtEventInput<'_>,
        clock: FrameClock,
        subsys: &mut GuestSubsystems,
        engine: &mut KodoEngine,
    ) {
        let trimmed_name = ev.adapter_name.trim();
        if !trimmed_name.is_empty() {
            self.last_adapter_name.clear();
            self.last_adapter_name.push_str(trimmed_name);
        }
        if ev.discoverable {
            self.requested_at = None;
        } else {
            self.cancel_grace_until = None;
        }

        let pre_ack_grace =
            !ev.discoverable && ev.fault.is_none() && self.in_pre_ack_grace(clock.now, subsys);

        if !ev.discoverable && !pre_ack_grace && subsys.is_bt_pairing_active() {
            self.requested_at = None;
            subsys.on_set_pairing_mode(false);
        }
        subsys.on_bt_devices_observed(ev.devices, clock.now_ms);

        self.last_discoverable = ev.discoverable;
        let post_cancel_grace = ev.discoverable
            && !subsys.is_bt_pairing_active()
            && self
                .cancel_grace_until
                .is_some_and(|until| clock.now < until);
        let eff_discoverable = (ev.discoverable && !post_cancel_grace) || pre_ack_grace;
        let eff_remaining = if pre_ack_grace && ev.remaining_s == 0 {
            120
        } else if eff_discoverable {
            ev.remaining_s
        } else {
            0
        };
        let eff_expired = !eff_discoverable
            && self.cancel_kind != PairingCancelKind::Manual
            && engine.frame().pairing.session.is_expired();
        apply_bt_event_to_kodo(
            engine,
            &BtEventSnapshot {
                adapter_name: ev.adapter_name,
                discoverable: eff_discoverable,
                remaining_s: eff_remaining,
                expired: eff_expired,
                devices: ev.devices,
                fault: ev.fault,
            },
            clock.elapsed_s,
        );
    }

    /// Consume an authoritative Layer-1 `HalEvent::BtDeviceBonded` (`0x0023`) edge for either a
    /// brand-new bond or a same-phone `JustWorksRepairing` re-authorization.
    pub(super) fn on_device_bonded(
        &mut self,
        ev: BtDeviceBondedInput<'_>,
        clock: FrameClock,
        subsys: &mut GuestSubsystems,
        engine: &mut KodoEngine,
    ) -> BtBondedOutcome {
        self.requested_at = None;
        self.cancel_kind = PairingCancelKind::None;
        if self.last_discoverable || subsys.is_bt_pairing_active() {
            self.cancel_grace_until = Some(clock.now + PAIRING_ACK_GRACE);
            subsys.push_hal(HalCommand::BtCancelPairing);
        }
        let paired_mac = {
            let trimmed = ev.mac.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_ascii_uppercase())
        };
        let paired_name = {
            let trimmed = ev.name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        subsys.on_new_phone_paired(
            paired_mac.clone(),
            paired_name.clone(),
            ev.connected,
            clock.now_ms,
        );
        engine.on_new_bt_device_paired_with_mac(paired_mac.as_deref(), paired_name.as_deref());
        BtBondedOutcome {
            paired_mac,
            paired_name,
        }
    }

    /// Consume an authoritative Layer-1 `HalEvent::BtPairingEnded` (`0x0024`) edge.
    pub(super) fn on_pairing_ended(
        &mut self,
        reason: BtPairingEndReason,
        now: Instant,
        subsys: &mut GuestSubsystems,
        engine: &mut KodoEngine,
    ) {
        if reason != BtPairingEndReason::Fault && self.in_pre_ack_grace(now, subsys) {
            return;
        }
        self.requested_at = None;
        if subsys.is_bt_pairing_active() {
            subsys.on_set_pairing_mode(false);
        }
        match reason {
            BtPairingEndReason::Bonded => {
                self.cancel_kind = PairingCancelKind::None;
            }
            BtPairingEndReason::TimedOut => {
                self.cancel_kind = PairingCancelKind::None;
                engine.set_pairing_state(false, 0.0, true, &self.last_adapter_name);
            }
            BtPairingEndReason::Cancelled => {
                let expired =
                    std::mem::take(&mut self.cancel_kind) == PairingCancelKind::LocalExpired;
                engine.set_pairing_state(false, 0.0, expired, &self.last_adapter_name);
            }
            BtPairingEndReason::Fault => {
                self.cancel_kind = PairingCancelKind::None;
                engine.set_pairing_state(false, 0.0, false, &self.last_adapter_name);
            }
        }
    }
}
