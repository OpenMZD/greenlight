// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth paired-device cache hydration, CarPlay MAC resolution, and pairing/bond state sync.

use super::FrameClock;
use crate::guest_storage::{CachedPairedDevice, MAX_CACHED_PAIRED_DEVICES};
use crate::pairing::apply_bt_event_to_kodo;
use crate::subsystems::{GuestSubsystems, normalize_device_name};
use greenlight_kodo::state::{KodoEngine, PairedDeviceUi};
use mzd_protocol::{BluetoothDevice, HalCommand};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Bounded grace while `mzdd` enables BlueZ `Powered -> Pairable -> Discoverable` (up to <= 3 s
/// retries before `mzdd` emits `discoverable=true` or `fault=Some(...)`), plus post-cancel grace.
pub(super) const PAIRING_ACK_GRACE: Duration = Duration::from_secs(4);

/// Legacy cold-boot grace fallback for older `mzdd` builds that do not signal `bt_ready=true`
/// (`MZD_BT_FLAG_READY`), preventing pre-`bluetoothd` empty `HalEvent::Bluetooth` replays
/// (`t ~ 1.8 s`) from flashing `"Pair Phone"` before BlueZ finishes loading. On `bt_ready`-capable
/// `mzdd`, `bt_ready=true && fault=None` reconciles deterministically at `T+0 ms` with zero wait.
pub(super) const BOOT_BT_CACHE_GRACE: Duration = Duration::from_secs(8);

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct BootBtCacheState {
    /// `true` while cold-boot UI is displaying persisted `cached_paired_devices` awaiting
    /// authoritative BlueZ startup (or user forget/clear/pairing action).
    active: bool,
    /// `true` once Layer-1 `mzdd` has ever signaled `bt_ready=true` (`MZD_BT_FLAG_READY`,
    /// `fault=None`), distinguishing deterministic `bt_ready`-capable `mzdd` from legacy daemons.
    saw_bt_ready: bool,
    /// `true` if a non-ready empty `HalEvent::Bluetooth` (`bt_ready=false, fault=None`) arrived
    /// while `active`, arming the bounded 8 s legacy fallback.
    observed_empty_hal_bt: bool,
    /// `true` if an authoritative empty `HalEvent::Bluetooth` (`bt_ready=true, fault=None`)
    /// arrived while CarPlay was already live, deferring empty-list reconciliation until CarPlay
    /// disconnects (no 8 s delay).
    observed_ready_empty_hal_bt: bool,
}

impl BootBtCacheState {
    pub(super) const fn new(has_cached_devices: bool) -> Self {
        Self {
            active: has_cached_devices,
            saw_bt_ready: false,
            observed_empty_hal_bt: false,
            observed_ready_empty_hal_bt: false,
        }
    }

    pub(super) fn arm_cached_devices(&mut self) {
        self.active = true;
        self.observed_empty_hal_bt = false;
        self.observed_ready_empty_hal_bt = false;
    }

    pub(super) fn on_user_mutation(&mut self) {
        self.active = false;
        self.observed_empty_hal_bt = false;
        self.observed_ready_empty_hal_bt = false;
    }

    /// Returns `true` when an early/non-ready/faulted empty `HalEvent::Bluetooth` should preserve
    /// the hydrated paired-phone cache instead of flashing `"Pair Phone"` before BlueZ is ready.
    pub(super) fn should_preserve_cached_on_bt_event(
        &mut self,
        devices: &[BluetoothDevice],
        discoverable: bool,
        bt_ready: bool,
        fault: Option<&str>,
        boot_elapsed: Duration,
        carplay_live: bool,
    ) -> bool {
        if bt_ready && fault.is_none() {
            self.saw_bt_ready = true;
        }
        if !self.active {
            return false;
        }
        if !devices.is_empty() || discoverable {
            self.active = false;
            self.observed_empty_hal_bt = false;
            self.observed_ready_empty_hal_bt = false;
            return false;
        }
        if fault.is_some() {
            self.observed_empty_hal_bt = false;
            self.observed_ready_empty_hal_bt = false;
            return true;
        }
        if bt_ready {
            if carplay_live {
                self.observed_empty_hal_bt = false;
                self.observed_ready_empty_hal_bt = true;
                return true;
            }
            self.active = false;
            self.observed_empty_hal_bt = false;
            self.observed_ready_empty_hal_bt = false;
            return false;
        }
        self.observed_ready_empty_hal_bt = false;
        self.observed_empty_hal_bt = true;
        if boot_elapsed < BOOT_BT_CACHE_GRACE || carplay_live {
            true
        } else {
            self.active = false;
            self.observed_empty_hal_bt = false;
            false
        }
    }

    /// Reconcile back to empty `[]` on the 1 Hz tick when `!carplay_live` and EITHER:
    /// - `mzdd` already sent an authoritative `bt_ready=true, fault=None, devices=[]` snapshot
    ///   while CarPlay was live (`T+0 ms` reconciliation upon disconnect), OR
    /// - a legacy `mzdd` sent `bt_ready=false, fault=None, devices=[]` and `BOOT_BT_CACHE_GRACE`
    ///   (8 s) elapsed.
    pub(super) fn should_expire_grace(
        &mut self,
        boot_elapsed: Duration,
        carplay_live: bool,
    ) -> bool {
        if !self.active || carplay_live {
            return false;
        }
        if self.observed_ready_empty_hal_bt
            || (self.observed_empty_hal_bt && boot_elapsed >= BOOT_BT_CACHE_GRACE)
        {
            self.active = false;
            self.observed_empty_hal_bt = false;
            self.observed_ready_empty_hal_bt = false;
            true
        } else {
            false
        }
    }

    /// Returns `true` when an accepted `HalEvent::Bluetooth` snapshot is authoritative enough to
    /// update persisted `cached_paired_devices` in `$MZD_GUEST_DIR/settings.json`.
    pub(super) const fn should_sync_disk_cache(
        &self,
        bt_ready: bool,
        fault: Option<&str>,
        devices: &[BluetoothDevice],
    ) -> bool {
        fault.is_none() && (bt_ready || !devices.is_empty() || !self.saw_bt_ready)
    }
}

pub(super) fn cached_paired_devices_to_ui(cached: &[CachedPairedDevice]) -> Vec<PairedDeviceUi> {
    cached
        .iter()
        .take(MAX_CACHED_PAIRED_DEVICES)
        .map(|d| PairedDeviceUi::new(&d.name, false, false))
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

/// Convert live BlueZ `BluetoothDevice` list into compact `CachedPairedDevice` entries, placing the
/// active/most-recently-connected phone first so next boot shows the primary phone from Frame 0.
pub(super) fn bt_devices_to_cached(
    devices: &[BluetoothDevice],
    preferred_name: Option<&str>,
    prev_primary_name: Option<&str>,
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
    let priority_name = preferred_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.connected || d.connecting)
                .map(|d| d.name.trim())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| prev_primary_name.map(str::trim).filter(|s| !s.is_empty()));
    if let Some(target) = priority_name
        && let Some(pos) = out.iter().position(|d| d.name.eq_ignore_ascii_case(target))
        && pos > 0
    {
        let primary = out.remove(pos);
        out.insert(0, primary);
    }
    out
}

pub(super) fn snapshot_bt_devices(devices: &[BluetoothDevice]) -> HashMap<String, bool> {
    devices
        .iter()
        .map(|d| (d.address.to_ascii_uppercase(), d.connected))
        .collect()
}

pub(super) fn pairing_has_new_device(
    baseline: &HashMap<String, bool>,
    devices: &[BluetoothDevice],
) -> bool {
    devices
        .iter()
        .any(|d| !baseline.contains_key(&d.address.to_ascii_uppercase()))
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

    if let Some(live_norm) = live_device_name.and_then(normalize_device_name)
        && let Some(dev) = devices.iter().find(|d| {
            not_excluded(&d.address)
                && normalize_device_name(&d.name).as_deref() == Some(live_norm.as_str())
        })
    {
        return Some(dev.address.clone());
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

#[derive(Debug, Clone, Copy)]
struct PairMatchFlags {
    brand_new_phone: bool,
    ssp_repair_done: bool,
    same_phone_reconnected: bool,
    mzdd_closed_early_on_bond: bool,
}

impl PairMatchFlags {
    const fn any(self) -> bool {
        self.brand_new_phone
            || self.ssp_repair_done
            || self.same_phone_reconnected
            || self.mzdd_closed_early_on_bond
    }
}

/// Identify the exact newly bonded / re-paired device from `HalEvent::Bluetooth` so post-bond
/// `ConnectSession { bt_mac }` and `explicit_connect_target` bind strictly to the new phone.
fn find_newly_paired_device<'a>(
    baseline: Option<&HashMap<String, bool>>,
    ssp_accepted_addr: Option<&str>,
    devices: &'a [BluetoothDevice],
    flags: PairMatchFlags,
) -> Option<&'a BluetoothDevice> {
    if flags.brand_new_phone
        && let Some(base) = baseline
        && let Some(dev) = devices
            .iter()
            .find(|d| !base.contains_key(&d.address.to_ascii_uppercase()))
    {
        return Some(dev);
    }
    if flags.ssp_repair_done
        && let Some(mac) = ssp_accepted_addr
        && let Some(dev) = devices.iter().find(|d| d.address.eq_ignore_ascii_case(mac))
    {
        return Some(dev);
    }
    if flags.same_phone_reconnected
        && let Some(base) = baseline
        && let Some(dev) = devices
            .iter()
            .find(|d| d.connected && base.get(&d.address.to_ascii_uppercase()) == Some(&false))
    {
        return Some(dev);
    }
    if flags.mzdd_closed_early_on_bond {
        return devices
            .iter()
            .find(|d| d.connected)
            .or_else(|| (devices.len() == 1).then_some(&devices[0]));
    }
    None
}

/// Returns `true` when forgetting `addr` removes the last remaining paired Bluetooth phone.
pub(super) fn is_forgetting_last_bt_device(devices: &[BluetoothDevice], addr: &str) -> bool {
    !devices
        .iter()
        .any(|d| !d.address.eq_ignore_ascii_case(addr))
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

/// Synchronizes Layer-1 `HalEvent::Bluetooth` discoverability & brand-new / same-phone re-paired
/// detection with `GuestSubsystems` (`PAIR_COEX_1` + deferred `SetRadioCoex` flush) and `KodoEngine`.
#[derive(Debug, Default)]
pub(super) struct BtPairingSync {
    baseline_devices: Option<HashMap<String, bool>>,
    ssp_accepted_addr: Option<String>,
    requested_at: Option<Instant>,
    cancel_grace_until: Option<Instant>,
    last_discoverable: bool,
    explicit_cancel: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct BtPairEventOutcome {
    pub(super) new_phone_paired: bool,
    pub(super) paired_mac: Option<String>,
    pub(super) paired_name: Option<String>,
}

impl BtPairingSync {
    pub(super) fn on_start_pairing(&mut self, devices: &[BluetoothDevice], now: Instant) {
        self.baseline_devices = Some(snapshot_bt_devices(devices));
        self.ssp_accepted_addr = None;
        self.requested_at = Some(now);
        self.cancel_grace_until = None;
        self.explicit_cancel = false;
    }

    pub(super) fn on_ssp_accepted(&mut self, addr: &str) {
        if self.baseline_devices.is_some() {
            self.ssp_accepted_addr = Some(addr.to_ascii_uppercase());
        }
    }

    pub(super) fn on_cancel_pairing(&mut self, expired: bool, now: Instant) {
        self.baseline_devices = None;
        self.ssp_accepted_addr = None;
        self.requested_at = None;
        self.cancel_grace_until = Some(now + PAIRING_ACK_GRACE);
        self.explicit_cancel = !expired;
    }

    fn clear_active_pairing(&mut self) {
        self.baseline_devices = None;
        self.ssp_accepted_addr = None;
        self.requested_at = None;
    }

    fn refresh_baseline_disconnections(&mut self, devices: &[BluetoothDevice]) {
        if let Some(ref mut base) = self.baseline_devices {
            for (mac, was_conn) in base.iter_mut() {
                if *was_conn
                    && !devices
                        .iter()
                        .any(|d| d.address.eq_ignore_ascii_case(mac) && d.connected)
                {
                    *was_conn = false;
                }
            }
        }
    }

    fn detect_pair_match(&self, ev: BtEventInput<'_>) -> PairMatchFlags {
        let brand_new_phone = self
            .baseline_devices
            .as_ref()
            .is_some_and(|base| pairing_has_new_device(base, ev.devices));
        let ssp_repair_done = self.baseline_devices.is_some()
            && self.ssp_accepted_addr.as_deref().is_some_and(|mac| {
                ev.devices
                    .iter()
                    .any(|d| d.address.eq_ignore_ascii_case(mac) && d.connected)
                    || (self.last_discoverable && !ev.discoverable && ev.fault.is_none())
            });
        let same_phone_reconnected = (self.last_discoverable || ev.discoverable)
            && self.baseline_devices.as_ref().is_some_and(|base| {
                ev.devices.iter().any(|d| {
                    d.connected && base.get(&d.address.to_ascii_uppercase()) == Some(&false)
                })
            });
        let mzdd_closed_early_on_bond = self.baseline_devices.is_some()
            && self.last_discoverable
            && !ev.discoverable
            && !self.explicit_cancel
            && ev.fault.is_none()
            && ev.remaining_s > 0
            && !ev.devices.is_empty();
        PairMatchFlags {
            brand_new_phone,
            ssp_repair_done,
            same_phone_reconnected,
            mzdd_closed_early_on_bond,
        }
    }

    pub(super) fn on_bt_event(
        &mut self,
        ev: BtEventInput<'_>,
        clock: FrameClock,
        subsys: &mut GuestSubsystems,
        engine: &mut KodoEngine,
    ) -> BtPairEventOutcome {
        if ev.discoverable {
            self.requested_at = None;
        } else {
            self.cancel_grace_until = None;
        }
        self.refresh_baseline_disconnections(ev.devices);

        let flags = self.detect_pair_match(ev);
        let new_phone_paired = flags.any();
        let paired_device = if new_phone_paired {
            find_newly_paired_device(
                self.baseline_devices.as_ref(),
                self.ssp_accepted_addr.as_deref(),
                ev.devices,
                flags,
            )
        } else {
            None
        };
        let paired_mac = paired_device.map(|d| d.address.clone());
        let paired_name = paired_device
            .map(|d| d.name.trim().to_string())
            .filter(|s| !s.is_empty());
        let paired_connected = paired_device.is_some_and(|d| d.connected);

        let pre_ack_grace = !ev.discoverable
            && ev.fault.is_none()
            && !new_phone_paired
            && subsys.is_bt_pairing_active()
            && !self.last_discoverable
            && self
                .requested_at
                .is_some_and(|t| clock.now.saturating_duration_since(t) < PAIRING_ACK_GRACE);

        if new_phone_paired {
            self.clear_active_pairing();
            if ev.discoverable {
                self.cancel_grace_until = Some(clock.now + PAIRING_ACK_GRACE);
                subsys.push_hal(HalCommand::BtCancelPairing);
            }
            subsys.on_new_phone_paired(
                paired_mac.clone(),
                paired_name.clone(),
                paired_connected,
                clock.now_ms,
            );
        } else {
            if (self.last_discoverable && !ev.discoverable)
                || (!ev.discoverable && !pre_ack_grace && subsys.is_bt_pairing_active())
            {
                self.clear_active_pairing();
                if subsys.is_bt_pairing_active() {
                    subsys.on_set_pairing_mode(false);
                }
            }
            subsys.on_bt_devices_observed(ev.devices, clock.now_ms);
        }

        let timed_out_now = self.last_discoverable
            && !ev.discoverable
            && !new_phone_paired
            && !self.explicit_cancel
            && ev.fault.is_none()
            && ev.remaining_s == 0;
        self.last_discoverable = ev.discoverable;
        let post_cancel_grace = ev.discoverable
            && !subsys.is_bt_pairing_active()
            && self
                .cancel_grace_until
                .is_some_and(|until| clock.now < until);
        let eff_discoverable =
            (ev.discoverable && !new_phone_paired && !post_cancel_grace) || pre_ack_grace;
        let eff_remaining = if pre_ack_grace && ev.remaining_s == 0 {
            120
        } else if eff_discoverable {
            ev.remaining_s
        } else {
            0
        };
        let eff_expired = !eff_discoverable
            && !new_phone_paired
            && !self.explicit_cancel
            && (timed_out_now || engine.frame().pairing_expired);
        apply_bt_event_to_kodo(
            engine,
            ev.adapter_name,
            eff_discoverable,
            eff_remaining,
            eff_expired,
            ev.devices,
            ev.fault,
            clock.elapsed_s,
        );
        if new_phone_paired {
            engine.on_new_bt_device_paired_named(paired_name.as_deref());
        }
        BtPairEventOutcome {
            new_phone_paired,
            paired_mac,
            paired_name,
        }
    }
}
