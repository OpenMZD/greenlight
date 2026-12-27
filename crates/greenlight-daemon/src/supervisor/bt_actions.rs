// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth pairing/device-management `KodoAction` handlers (`StartBtPairing`, `CancelBtPairing`,
//! `ConnectPairedDevice`, `DisconnectPairedDevice`, `CancelBtConnect`, `ForgetPairedDevice`,
//! `RespondSspConfirm`, `RequestClearPairings`).

use super::FrameClock;
use super::bt_pairing::{
    connected_bt_mac, is_forgetting_last_bt_device, resolve_active_carplay_bt_mac,
};
use super::ctx::SupervisorCtx;
use super::vehicle_echo::send_hal_cmd_tracked;
use greenlight_kodo::state::KodoAction;
use mzd_protocol::HalCommand;

impl SupervisorCtx {
    pub(super) fn dispatch_bt_action(&mut self, act: KodoAction, clock: FrameClock) {
        let carplay_live = self.cp_video.last_carplay_live;
        match act {
            KodoAction::StartBtPairing => {
                self.bt.boot_cache.on_user_mutation();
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
            KodoAction::CancelBtPairing { expired } => {
                self.bt.pairing.on_cancel_pairing(expired, clock.now);
                self.subsys.on_set_pairing_mode(false);
                self.subsys.push_hal(HalCommand::BtCancelPairing);
            }
            KodoAction::ConnectPairedDevice(idx) => {
                self.handle_connect_paired_device(idx, carplay_live, clock);
            }
            KodoAction::DisconnectPairedDevice { index, name } => {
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
                    let _ = send_hal_cmd_tracked(
                        &mut self.mzd,
                        &mut self.hal.ack_tracker,
                        HalCommand::BtDisconnect { address: addr },
                    );
                }
            }
            KodoAction::CancelBtConnect => {
                let pending_mac = self.bt.active_connect_mac.take();
                let cancel_mac = if carplay_live {
                    pending_mac
                } else {
                    pending_mac.or_else(|| connected_bt_mac(&self.bt.devices))
                };
                self.subsys
                    .on_cancel_carplay_connect_session(cancel_mac.clone(), carplay_live);
                if let Some(addr) = cancel_mac {
                    let _ = send_hal_cmd_tracked(
                        &mut self.mzd,
                        &mut self.hal.ack_tracker,
                        HalCommand::BtDisconnect { address: addr },
                    );
                }
            }
            KodoAction::ForgetPairedDevice { index, name } => {
                self.handle_forget_paired_device(index, name.as_str(), carplay_live, clock);
            }
            KodoAction::RespondSspConfirm { accepted } => {
                if let Some(addr) = self.bt.pending_ssp_addr.take() {
                    if accepted {
                        self.bt.pairing.on_ssp_accepted(&addr);
                    }
                    let _ = send_hal_cmd_tracked(
                        &mut self.mzd,
                        &mut self.hal.ack_tracker,
                        HalCommand::BtRespondSsp {
                            address: addr,
                            accepted,
                        },
                    );
                }
            }
            KodoAction::RequestClearPairings => {
                self.bt.boot_cache.on_user_mutation();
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
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::BtClearAll,
                );
            }
            _ => {}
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
            Some(mac),
            Some(target_name),
            active_other_mac.clone(),
            carplay_live,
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
            let _ = send_hal_cmd_tracked(
                &mut self.mzd,
                &mut self.hal.ack_tracker,
                HalCommand::BtDisconnect { address: old_mac },
            );
        }
    }

    fn handle_forget_paired_device(
        &mut self,
        index: usize,
        name: &str,
        carplay_live: bool,
        clock: FrameClock,
    ) {
        self.bt.boot_cache.on_user_mutation();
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
        let _ = send_hal_cmd_tracked(
            &mut self.mzd,
            &mut self.hal.ack_tracker,
            HalCommand::BtForget { address: addr },
        );
    }
}
