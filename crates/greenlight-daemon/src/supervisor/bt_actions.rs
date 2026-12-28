// SPDX-License-Identifier: GPL-3.0-or-later
//! Exhaustively typed Bluetooth pairing & device-management action handlers shared by both
//! `KodoAction` dispatch and local UDP `glctl` commands (zero duplicate BT state machines).

use super::FrameClock;
use super::bt_pairing::{
    connected_bt_mac, is_forgetting_last_bt_device, resolve_active_carplay_bt_mac,
};
use super::ctx::{BtDeviceSource, SupervisorCtx};
use greenlight_kodo::state::StackStr;
use mzd_protocol::HalCommand;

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
                self.bt.device_source = BtDeviceSource::Unverified;
                self.bt.active_connect_mac = None;
                self.bt
                    .pairing
                    .on_start_pairing(&self.bt.devices, clock.now);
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
                    if accepted {
                        self.bt.pairing.on_ssp_accepted(&addr);
                    }
                    let _ = self.hal.send_hal(HalCommand::BtRespondSsp {
                        address: addr,
                        accepted,
                    });
                }
            }
            BtAction::ClearAll => {
                self.bt.device_source = BtDeviceSource::Unverified;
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
        self.bt.device_source = BtDeviceSource::Unverified;
        let Some(dev) = self.bt.devices.get(index).filter(|d| d.name == name) else {
            let _ = self.storage.remove_cached_paired_device(None, Some(name));
            return;
        };
        let addr = dev.address.clone();
        let forgetting_last = is_forgetting_last_bt_device(&self.bt.devices, &addr);
        let _ = self
            .storage
            .remove_cached_paired_device(Some(&addr), Some(name));
        self.bt.active_connect_mac = None;
        if carplay_live {
            self.teardown_local_carplay_video(clock.elapsed_s);
        }
        if forgetting_last {
            self.subsys.on_clear_carplay_pairings(
                carplay_live,
                clock.now_ms,
                &mut self.engine,
                clock.elapsed_s,
            );
        } else {
            self.subsys.on_forget_carplay_device(
                Some(addr.clone()),
                None,
                carplay_live,
                clock.now_ms,
                &mut self.engine,
                clock.elapsed_s,
            );
        }
        let _ = self.hal.send_hal(HalCommand::BtForget { address: addr });
    }
}
