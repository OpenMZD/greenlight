// SPDX-License-Identifier: GPL-3.0-or-later
//! Exhaustively typed Bluetooth pairing, device-management action, and inbound Layer-1
//! `HalEvent::Bluetooth` / `HalEvent::BtDeviceBonded` handlers on [`SupervisorCtx`].

use super::FrameClock;
use super::bt_pairing::{
    BtDeviceBondedInput, BtEventInput, CachedPrimaryHint, bt_devices_to_cached, connected_bt_mac,
    resolve_active_carplay_bt_mac, should_preserve_hydrated_bt_cache, should_sync_bt_disk_cache,
};
use super::ctx::SupervisorCtx;
use crate::subsystems::{
    ActiveCarPlayTransport, ForgetCarPlayScope, PendingTargetState, normalize_device_name,
};
use greenlight_kodo::state::StackStr;
use mzd_protocol::{BluetoothDevice, HalCommand};

/// Narrow typed Bluetooth action set guaranteeing compiler-verified exhaustive dispatch.
pub(super) enum BtAction {
    StartPairing,
    CancelPairing { expired: bool },
    ConnectDevice(usize),
    DisconnectDevice { index: usize, name: StackStr<32> },
    CancelConnect,
    ForgetDevice { index: usize, name: StackStr<32> },
    RespondSspConfirm { accepted: bool },
    ClearAll,
}

impl SupervisorCtx {
    pub(super) fn dispatch_bt_action(&mut self, act: BtAction, clock: FrameClock) {
        let carplay_live = self.video.is_carplay_live();
        match act {
            BtAction::StartPairing => {
                self.bt.hydrating_from_cache = false;
                self.bt.active_connect_mac = None;
                self.bt
                    .pairing
                    .on_start_pairing(clock.now, &mut self.engine, clock.elapsed_s);
                let active_mac = resolve_active_carplay_bt_mac(
                    &self.bt.devices,
                    self.bt.last_active_carplay_mac.as_deref(),
                    self.subsys.last_carplay_device(),
                    None,
                );
                if carplay_live {
                    self.bt.last_active_carplay_mac = None;
                    self.teardown_local_carplay_video(clock.elapsed_s);
                }
                self.subsys.on_set_pairing_mode(true);
                self.subsys.on_disconnect_carplay_session(
                    active_mac,
                    false,
                    carplay_live,
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
                self.subsys.push_hal(HalCommand::BtStartPairing);
            }
            BtAction::CancelPairing { expired } => {
                self.bt.pairing.on_cancel_pairing(
                    expired,
                    clock.now,
                    &mut self.engine,
                    clock.elapsed_s,
                );
                self.subsys.on_set_pairing_mode(false);
                self.subsys.push_hal(HalCommand::BtCancelPairing);
            }
            BtAction::ConnectDevice(idx) => {
                self.handle_connect_paired_device(idx, carplay_live, clock);
            }
            BtAction::DisconnectDevice { index, name } => {
                if let Some(dev) = self
                    .bt
                    .devices
                    .get(index)
                    .filter(|d| d.name == name.as_str())
                {
                    let addr = dev.address.clone();
                    self.bt.active_connect_mac = None;
                    if carplay_live {
                        self.teardown_local_carplay_video(clock.elapsed_s);
                    }
                    self.subsys.on_disconnect_carplay_session(
                        Some(addr.clone()),
                        false,
                        carplay_live,
                        clock.now_ms,
                        &mut self.engine,
                        clock.elapsed_s,
                    );
                    let _ = self
                        .hal
                        .send_hal(HalCommand::BtDisconnect { address: addr });
                }
            }
            BtAction::CancelConnect => {
                let pending_mac = self.bt.active_connect_mac.take();
                let cancel_mac = if carplay_live {
                    pending_mac
                } else {
                    pending_mac.or_else(|| connected_bt_mac(&self.bt.devices))
                };
                self.subsys
                    .on_cancel_carplay_connect_session(cancel_mac.clone(), carplay_live);
                if let Some(addr) = cancel_mac {
                    let _ = self
                        .hal
                        .send_hal(HalCommand::BtDisconnect { address: addr });
                }
            }
            BtAction::ForgetDevice { index, name } => {
                self.handle_forget_paired_device(index, name.as_str(), carplay_live, clock);
            }
            BtAction::RespondSspConfirm { accepted } => {
                if let Some(addr) = self.bt.pending_ssp_addr.take() {
                    let _ = self.hal.send_hal(HalCommand::BtRespondSsp {
                        address: addr,
                        accepted,
                    });
                }
            }
            BtAction::ClearAll => {
                self.bt.hydrating_from_cache = false;
                let _ = self.storage.clear_cached_paired_devices();
                self.bt.active_connect_mac = None;
                if carplay_live {
                    self.teardown_local_carplay_video(clock.elapsed_s);
                }
                self.subsys.on_clear_carplay_pairings(
                    carplay_live,
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
                let _ = self.hal.send_hal(HalCommand::BtClearAll);
            }
        }
    }

    fn handle_connect_paired_device(&mut self, idx: usize, carplay_live: bool, clock: FrameClock) {
        let Some(dev) = self.bt.devices.get(idx) else {
            return;
        };
        let mac = dev.address.clone();
        let target_name = dev.name.clone();
        self.bt.active_connect_mac = Some(mac.clone());
        let active_other_mac = if carplay_live {
            self.teardown_local_carplay_video(clock.elapsed_s);
            let prev = resolve_active_carplay_bt_mac(
                &self.bt.devices,
                self.bt.last_active_carplay_mac.as_deref(),
                self.subsys.last_carplay_device(),
                Some(&mac),
            );
            self.bt.last_active_carplay_mac = None;
            prev
        } else {
            None
        };
        self.subsys.on_connect_carplay_session(
            crate::subsystems::ConnectCarPlayRequest {
                target_bt_mac: Some(mac),
                target_device_name: Some(target_name),
                active_bt_mac_to_preempt: active_other_mac.clone(),
                force_local_teardown: carplay_live,
            },
            clock.now_ms,
            &mut self.engine,
            clock.elapsed_s,
        );
        if let Some(old_mac) = active_other_mac
            && self
                .bt
                .devices
                .iter()
                .any(|d| d.address.eq_ignore_ascii_case(&old_mac) && d.connected)
        {
            let _ = self
                .hal
                .send_hal(HalCommand::BtDisconnect { address: old_mac });
        }
    }

    fn handle_forget_paired_device(
        &mut self,
        index: usize,
        name: &str,
        carplay_live: bool,
        clock: FrameClock,
    ) {
        self.bt.hydrating_from_cache = false;
        let Some(dev) = self.bt.devices.get(index).filter(|d| d.name == name) else {
            let _ = self.storage.remove_cached_paired_device(None, Some(name));
            return;
        };
        let addr = dev.address.clone();
        let dev_bt_connected = dev.connected;
        let forgetting_last = is_forgetting_last_bt_device(&self.bt.devices, &addr);
        let session_live = carplay_live || self.subsys.modes.carplay_connected();
        let _ = self
            .storage
            .remove_cached_paired_device(Some(&addr), Some(name));

        let video_ready = self.video.is_carplay_video_ready();
        let plan = plan_forget_paired_device(ForgetDeviceMatchInput {
            addr: &addr,
            name,
            dev_bt_connected,
            forgetting_last,
            active_session: ActiveCarPlaySessionSnapshot {
                session_live,
                video_live: video_ready || self.video.dmabuf_stream_live(),
                transport: self.subsys.active_carplay_transport(),
                last_active_mac: self.bt.last_active_carplay_mac.as_deref(),
                device_name: self.subsys.last_carplay_device(),
            },
            active_connect_mac: self.bt.active_connect_mac.as_deref(),
            explicit_target: self.subsys.explicit_target_relation(&addr, Some(name)),
            pairing_handoff: self.subsys.pairing_handoff_relation(&addr),
            devices: &self.bt.devices,
        });
        // Mirror Kodo's immediate removal so back-to-back forgets before BlueZ's async
        // HalEvent::Bluetooth update keep indices, forgetting_last, and recovery lists in sync.
        self.bt.devices.remove(index);

        if plan.clear_active_connect_mac {
            self.bt.active_connect_mac = None;
        }
        if plan.clear_last_active_carplay_mac {
            self.bt.last_active_carplay_mac = None;
        }
        if plan.teardown_local_video {
            self.teardown_local_carplay_video(clock.elapsed_s);
        }
        match plan.continuity {
            ForgetContinuityPlan::ClearPairings {
                force_local_teardown,
            } => {
                self.subsys.on_clear_carplay_pairings(
                    force_local_teardown,
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
            }
            ForgetContinuityPlan::ForgetDevice(scope) => {
                self.subsys.on_forget_carplay_device(
                    Some(addr.clone()),
                    None,
                    scope,
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
            }
        }
        // Fallback safeguard: if an ambiguous duplicate-name row without bt_mac optimistically
        // cleared `carplay_live` on an unrelated device, silently restore live status gated on
        // actual DMABUF readiness (zero arrival side effects or fabricated CarPlayVideoReady).
        if plan.scope != ForgetCarPlayScope::ActiveSession
            && session_live
            && !self.engine.frame().carplay.live
        {
            self.engine
                .restore_live_carplay_state_silent(video_ready, self.subsys.last_carplay_device());
        }
        let _ = self.hal.send_hal(HalCommand::BtForget { address: addr });
    }

    pub(super) fn handle_hal_bluetooth(
        &mut self,
        adapter_name: &str,
        discoverable: bool,
        remaining_s: u16,
        bt_ready: bool,
        devices: Vec<BluetoothDevice>,
        fault: Option<&str>,
        clock: FrameClock,
    ) {
        let carplay_live = self.video.is_carplay_live() || self.subsys.modes.carplay_connected();
        if should_preserve_hydrated_bt_cache(
            self.bt.hydrating_from_cache,
            &devices,
            discoverable,
            bt_ready,
            fault,
        ) {
            self.bt.pairing.reconcile_hydrated_cache_fault(
                bt_ready,
                fault,
                carplay_live,
                &mut self.engine,
                clock.elapsed_s,
            );
            let keep_expired = self.engine.frame().pairing.session.is_expired();
            self.engine.set_pairing_state(
                discoverable,
                f32::from(remaining_s),
                keep_expired,
                adapter_name.trim(),
            );
            return;
        }
        self.bt.hydrating_from_cache = false;
        self.bt.pairing.on_bt_event(
            BtEventInput {
                adapter_name,
                discoverable,
                remaining_s,
                bt_ready,
                carplay_live,
                devices: &devices,
                fault,
            },
            clock,
            &mut self.subsys,
            &mut self.engine,
        );
        self.bt.devices = devices;
        if !self.boot.acc_on_reveal_emitted
            && !self.engine.frame().awake
            && !self.bt.devices.is_empty()
        {
            self.engine.arm_boot_veil_for_wake();
        }
        let authoritative = should_sync_bt_disk_cache(bt_ready, fault, &self.bt.devices);
        self.bt.live_devices_authoritative = authoritative;
        if authoritative {
            let prev_primary = self.storage.settings().cached_paired_devices.first();
            let prev_primary_mac = prev_primary.map(|d| d.address.clone());
            let prev_primary_name = prev_primary.map(|d| d.name.clone());
            let next_cached = bt_devices_to_cached(
                &self.bt.devices,
                CachedPrimaryHint {
                    preferred_mac: self.engine.preferred_primary_mac(),
                    preferred_name: self.engine.preferred_primary_name(),
                    fallback_mac: prev_primary_mac.as_deref(),
                    fallback_name: prev_primary_name.as_deref(),
                },
            );
            let _ = self.storage.sync_cached_paired_devices(&next_cached);
        }
    }

    pub(super) fn handle_hal_bt_device_bonded(
        &mut self,
        mac: &str,
        name: &str,
        connected: bool,
        repaired: bool,
        clock: FrameClock,
    ) {
        self.bt.hydrating_from_cache = false;
        let outcome = self.bt.pairing.on_device_bonded(
            BtDeviceBondedInput {
                mac,
                name,
                connected,
            },
            clock,
            &mut self.subsys,
            &mut self.engine,
        );
        if let Some(ref bonded_mac) = outcome.paired_mac {
            self.bt.active_connect_mac = Some(bonded_mac.clone());
        }
        gl_log!(
            "BT_NEW_PHONE_PAIRED: mac={} name='{}' connected={} repaired={}",
            outcome.paired_mac.as_deref().unwrap_or("<unknown>"),
            outcome.paired_name.as_deref().unwrap_or("<unnamed>"),
            connected,
            repaired
        );
    }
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
