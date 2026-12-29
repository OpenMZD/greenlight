// SPDX-License-Identifier: GPL-3.0-or-later
//! Exhaustively typed Bluetooth pairing, device-management action, and inbound Layer-1
//! `HalEvent::Bluetooth` / `HalEvent::BtDeviceBonded` handlers on [`SupervisorCtx`].

use super::FrameClock;
use super::bt_pairing::{
    ActiveCarPlaySessionSnapshot, BtDeviceBondedInput, BtEventInput, CachedPrimaryHint,
    ForgetContinuityPlan, ForgetDeviceMatchInput, bt_devices_to_cached, connected_bt_mac,
    is_forgetting_last_bt_device, plan_forget_paired_device, resolve_active_carplay_bt_mac,
    should_preserve_hydrated_bt_cache, should_sync_bt_disk_cache,
};
use super::ctx::SupervisorCtx;
use crate::subsystems::ForgetCarPlayScope;
use greenlight_kodo::state::{KodoInput, StackStr};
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
                self.bt.pairing.on_start_pairing(clock.now);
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
                self.bt.pairing.on_cancel_pairing(expired, clock.now);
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
        if should_preserve_hydrated_bt_cache(
            self.bt.hydrating_from_cache,
            &devices,
            discoverable,
            bt_ready,
            fault,
        ) {
            self.engine.set_pairing_state(
                discoverable,
                f32::from(remaining_s),
                false,
                adapter_name.trim(),
            );
            let fault_val = fault.map(StackStr::from_str_trunc);
            self.engine
                .handle_input(KodoInput::CarPlayFault(fault_val), clock.elapsed_s);
            return;
        }
        self.bt.hydrating_from_cache = false;
        self.bt.pairing.on_bt_event(
            BtEventInput {
                adapter_name,
                discoverable,
                remaining_s,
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
