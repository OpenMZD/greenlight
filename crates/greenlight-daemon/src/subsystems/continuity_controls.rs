// SPDX-License-Identifier: GPL-3.0-or-later
//! Outbound CarPlay pairing, connect/disconnect, forget-device, and clear-pairings
//! session control methods on [`GuestSubsystems`].

use super::GuestSubsystems;
use super::explicit_target::{ConnectCarPlayRequest, ForgetCarPlayScope};
use greenlight_carplay::ContinuityCommand;
use greenlight_kodo::state::KodoEngine;
use mzd_protocol::{BluetoothDevice, HalCommand};

impl GuestSubsystems {
    /// Transition cleanly out of active Bluetooth discoverability after a newly bonded (or
    /// SSP re-paired) phone completes bare BlueZ `Bonded=true`.
    pub fn on_new_phone_paired(
        &mut self,
        bt_mac: Option<String>,
        device_name: Option<String>,
        target_bt_connected: bool,
        now_ms: u64,
    ) {
        self.reconnect_policy.on_explicit_connect_or_pair();
        self.sta_evict.on_shutdown_or_pairing();
        if !self.link.is_connected() {
            self.video_watchdog.clear_suppression();
        }
        self.push_hal(HalCommand::SetRadioCoex {
            wifi_priority: false,
        });
        self.pairing_coex
            .begin_post_bond_handoff(bt_mac.clone(), target_bt_connected, now_ms);
        self.explicit_target
            .arm_target(bt_mac.clone(), device_name, now_ms);
        self.focus.arm_explicit_connect_focus();
        self.push_continuity(ContinuityCommand::ConnectSession { bt_mac });
    }

    pub fn on_bt_devices_observed(&mut self, devices: &[BluetoothDevice], now_ms: u64) {
        if self.pairing_coex.on_bt_devices_observed(devices, now_ms) {
            self.push_hal(HalCommand::SetRadioCoex {
                wifi_priority: true,
            });
        }
    }

    /// Explicitly request `cprxd` to connect/resume a CarPlay session (`IPC_V1.md` §3.3 #14),
    /// ordering `DisconnectSession` before `ConnectSession` on a 2-phone hot-swap.
    pub fn on_connect_carplay_session(
        &mut self,
        req: ConnectCarPlayRequest,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        let carplay_was_active = req.force_local_teardown
            || self.modes.carplay_connected()
            || self.active_session.is_active();
        let pairing_active =
            self.is_bt_pairing_active() || engine.frame().pairing.session.is_active();
        if let Some(ipv4) = self.sta_evict.on_explicit_connect(
            carplay_was_active,
            engine.hw_reverse_engaged() || pairing_active,
            now_ms,
        ) {
            gl_log!(
                "WIFI_STA_EVICT: reason=connect_retry ipv4={}.{}.{}.{} target_bt_mac={}",
                ipv4[0],
                ipv4[1],
                ipv4[2],
                ipv4[3],
                req.target_bt_mac.as_deref().unwrap_or("<none>")
            );
            self.push_hal(HalCommand::EvictWifiSta { ipv4 });
        }
        self.pairing_coex.clear_handoff();
        self.reconnect_policy.on_explicit_connect_or_pair();
        let target_mac = req.target_bt_mac;
        if req.force_local_teardown || self.modes.carplay_connected() {
            self.push_continuity(ContinuityCommand::DisconnectSession {
                clear_bt_last: false,
                bt_mac: req.active_bt_mac_to_preempt,
            });
            self.force_local_carplay_teardown(now_ms, engine, now_s);
        }
        self.explicit_target
            .arm_target(target_mac.clone(), req.target_device_name, now_ms);
        self.focus.arm_explicit_connect_focus();
        self.push_continuity(ContinuityCommand::ConnectSession { bt_mac: target_mac });
    }

    pub fn on_cancel_carplay_connect_session(
        &mut self,
        bt_mac: Option<String>,
        carplay_live: bool,
    ) {
        self.pairing_coex.clear_handoff();
        self.explicit_target.clear_target();
        if carplay_live || self.modes.carplay_connected() {
            self.focus.disarm_backgrounded_explicit_connect();
            return;
        }
        self.on_cancel_carplay_connect();
        self.sta_evict.on_connect_cancelled();
        self.reconnect_policy.on_user_forget_or_cancel();
        self.push_continuity(ContinuityCommand::DisconnectSession {
            clear_bt_last: false,
            bt_mac,
        });
    }

    pub fn on_explicit_carplay_connect_requested(&mut self) {
        self.explicit_target.clear_target();
        self.focus.arm_explicit_connect_focus();
    }

    pub fn on_cancel_carplay_connect(&mut self) {
        self.pairing_coex.clear_handoff();
        self.explicit_target.clear_target();
        self.focus.cancel_explicit_connect();
    }

    pub fn on_shutdown_carplay_disconnect_sent(&mut self, sent_disconnect: bool) {
        self.sta_evict.on_shutdown_or_pairing();
        let target_bt_mac = self
            .active_session
            .transport()
            .wireless_bt_mac()
            .map(str::to_string);
        self.reconnect_policy
            .on_shutdown_disconnect_sent(sent_disconnect, target_bt_mac);
    }

    pub fn on_disconnect_carplay_session(
        &mut self,
        bt_mac: Option<String>,
        clear_bt_last: bool,
        force_local_teardown: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.pairing_coex.clear_handoff();
        self.explicit_target.clear_target();
        self.focus.clear_pending_foreground();
        self.reconnect_policy.on_user_disconnect_session();
        if !self.is_bt_pairing_active() {
            self.sta_evict.on_clean_disconnect(now_ms);
        }
        engine.clear_pending_carplay_foreground();
        let mark_bg =
            force_local_teardown || self.modes.carplay_connected() || !self.is_bt_pairing_active();
        self.focus
            .mark_backgrounded_after_disconnect_intent(self.modes.carplay_connected(), !mark_bg);
        if mark_bg {
            engine.disarm_boot_auto_launch();
        }
        self.push_continuity(ContinuityCommand::DisconnectSession {
            clear_bt_last,
            bt_mac,
        });
        if force_local_teardown {
            self.force_local_carplay_teardown(now_ms, engine, now_s);
        }
    }

    pub fn on_set_pairing_mode(&mut self, active: bool) {
        self.explicit_target.clear_target();
        if active {
            self.pairing_coex.enter_pairing_window();
            self.reconnect_policy.enter_pairing_window();
            self.sta_evict.on_shutdown_or_pairing();
            self.focus.clear_pending_foreground();
            self.video_watchdog.suppress_stale();
        } else {
            self.reconnect_policy.exit_pairing_window();
            if !self.link.is_connected() {
                self.video_watchdog.clear_suppression();
            }
            if self.pairing_coex.exit_pairing_window() {
                self.push_hal(HalCommand::SetRadioCoex {
                    wifi_priority: true,
                });
            }
        }
        self.push_continuity(ContinuityCommand::SetPairingMode { active });
    }

    /// Forward `ContinuityCommand::ForgetDevice` to `cprxd`, tearing down or cancelling local
    /// CarPlay state strictly when the forgotten phone is the active session or pending connect.
    pub fn on_forget_carplay_device(
        &mut self,
        bt_mac: Option<String>,
        controller_id: Option<String>,
        scope: ForgetCarPlayScope,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        let effective_scope = match scope {
            ForgetCarPlayScope::ActiveSession => ForgetCarPlayScope::ActiveSession,
            ForgetCarPlayScope::PendingConnect => {
                if bt_mac.as_deref().is_some_and(|mac| {
                    self.active_session
                        .transport()
                        .wireless_bt_mac()
                        .is_some_and(|a| a.eq_ignore_ascii_case(mac))
                }) {
                    ForgetCarPlayScope::ActiveSession
                } else {
                    ForgetCarPlayScope::PendingConnect
                }
            }
            ForgetCarPlayScope::Unrelated => {
                if let Some(mac) = bt_mac.as_deref() {
                    if self
                        .active_session
                        .transport()
                        .wireless_bt_mac()
                        .is_some_and(|a| a.eq_ignore_ascii_case(mac))
                    {
                        ForgetCarPlayScope::ActiveSession
                    } else if self.explicit_target.matches_mac(mac)
                        || self.pairing_coex.matches_handoff_target(mac)
                    {
                        ForgetCarPlayScope::PendingConnect
                    } else {
                        ForgetCarPlayScope::Unrelated
                    }
                } else {
                    ForgetCarPlayScope::Unrelated
                }
            }
        };
        match effective_scope {
            ForgetCarPlayScope::ActiveSession => {
                self.prepare_forget_or_clear(engine);
                self.push_continuity(ContinuityCommand::ForgetDevice {
                    bt_mac,
                    controller_id,
                });
                self.force_local_carplay_teardown(now_ms, engine, now_s);
            }
            ForgetCarPlayScope::PendingConnect => {
                self.clear_pending_connect_on_forget(engine);
                self.push_continuity(ContinuityCommand::ForgetDevice {
                    bt_mac,
                    controller_id,
                });
            }
            ForgetCarPlayScope::Unrelated => {
                if let Some(mac) = bt_mac.as_deref() {
                    self.reconnect_policy.on_unrelated_device_forgotten(mac);
                }
                self.push_continuity(ContinuityCommand::ForgetDevice {
                    bt_mac,
                    controller_id,
                });
            }
        }
    }

    pub fn on_clear_carplay_pairings(
        &mut self,
        force_local_teardown: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.prepare_forget_or_clear(engine);
        self.push_continuity(ContinuityCommand::ClearPairings);
        if force_local_teardown {
            self.force_local_carplay_teardown(now_ms, engine, now_s);
        }
    }

    fn clear_pending_connect_on_forget(&mut self, engine: &mut KodoEngine) {
        self.explicit_target.clear_target();
        self.focus.clear_pending_foreground();
        engine.clear_pending_carplay_foreground();
        if self.modes.carplay_connected() {
            if self.pairing_coex.finish_handoff_on_session_connected() {
                self.push_hal(HalCommand::SetRadioCoex {
                    wifi_priority: true,
                });
            }
            self.focus.disarm_backgrounded_explicit_connect();
        } else {
            self.pairing_coex.clear_handoff();
            self.reconnect_policy.on_user_forget_or_cancel();
            self.focus.cancel_explicit_connect();
            engine.disarm_boot_auto_launch();
        }
    }

    fn prepare_forget_or_clear(&mut self, engine: &mut KodoEngine) {
        self.pairing_coex.clear_handoff();
        self.explicit_target.clear_target();
        self.focus.clear_pending_foreground();
        self.reconnect_policy.on_user_forget_or_cancel();
        self.sta_evict.on_shutdown_or_pairing();
        engine.clear_pending_carplay_foreground();
        self.focus
            .mark_backgrounded_after_disconnect_intent(self.modes.carplay_connected(), false);
        engine.disarm_boot_auto_launch();
    }
}
