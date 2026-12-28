// SPDX-License-Identifier: GPL-3.0-or-later
//! `/run/cprxd/control.sock` Continuity lifecycle (`on_continuity_connected`,
//! `on_continuity_disconnected`), [`ContinuityEvent`] dispatch, and CarPlay attach/detach
//! coordination across `GuestSubsystems`'s owned sub-controllers.

use super::buttons::DaemonDirective;
use super::explicit_target::{ConnectCarPlayRequest, TargetMatch};
use super::focus::{FocusClock, FocusOutboxes, SessionConnectContext};
use super::reconnect::is_valid_bt_mac;
use super::{GuestSubsystems, push_bounded};
use crate::clock_sync::{PhoneTimeObservation, PhoneTimeUpdate};
use greenlight_carplay::{CallStatus, ContinuityCommand, ContinuityEvent};
use greenlight_kodo::state::{KodoEngine, KodoInput, StackStr};
use mzd_protocol::{AudioStream as MzdAudioStream, BluetoothDevice, HalCommand};

struct SessionStateInput {
    connected: bool,
    device_name: Option<String>,
    wireless: bool,
    bt_mac: Option<String>,
}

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
        let target_bt_mac = self.active_wireless_bt_mac.clone();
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

    pub fn on_forget_carplay_device(
        &mut self,
        bt_mac: Option<String>,
        controller_id: Option<String>,
        force_local_teardown: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.prepare_forget_or_clear(engine);
        self.push_continuity(ContinuityCommand::ForgetDevice {
            bt_mac,
            controller_id,
        });
        if force_local_teardown {
            self.force_local_carplay_teardown(now_ms, engine, now_s);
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

    fn prepare_forget_or_clear(&mut self, engine: &mut KodoEngine) {
        self.pairing_coex.clear_handoff();
        self.explicit_target.clear_target();
        self.focus.clear_pending_foreground();
        self.reconnect_policy.on_user_forget_or_cancel();
        engine.clear_pending_carplay_foreground();
        self.focus
            .mark_backgrounded_after_disconnect_intent(self.modes.carplay_connected(), false);
        engine.disarm_boot_auto_launch();
    }

    /// Synchronize initial Continuity commands immediately upon connecting (or reconnecting)
    /// to `/run/cprxd/control.sock` so `cprxd` receives Mazda OEM icons, night mode, audio
    /// readiness, nav gain/split, and pairing state BEFORE the first CarPlay RTSP `/info`.
    pub fn on_continuity_connected(&mut self) {
        self.link.mark_connected_and_synced();
        let night_enabled = self.night_sync.effective_night_mode();
        let pairing_active = self.is_bt_pairing_active();
        let icon_cmd = self.oem_icons.command_on_continuity_connect();
        let audio_ready_cmd = self.audio_nav.take_audio_output_ready_on_connect();
        let out = &mut self.outbox_continuity;
        // Preserve exact initial command ordering: SetAudioOutputReady, SetNightMode, SetNavGain,
        // SetNavSplit, SetPairingMode, SetOemIcons.
        if let Some(cmd) = audio_ready_cmd {
            push_bounded(out, cmd, "continuity");
        }
        push_bounded(
            out,
            ContinuityCommand::SetNightMode {
                enabled: night_enabled,
            },
            "continuity",
        );
        self.audio_nav
            .sync_nav_and_split_on_connect(|cmd| push_bounded(out, cmd, "continuity"));
        if pairing_active {
            push_bounded(
                out,
                ContinuityCommand::SetPairingMode { active: true },
                "continuity",
            );
        }
        if let Some(cmd) = icon_cmd {
            push_bounded(out, cmd, "continuity");
        }
    }

    /// Handle EOF/drop on `/run/cprxd/control.sock` (e.g. `cprxd` restart): clear active
    /// CarPlay session state and immediately restore balanced Wi-Fi/BT radio coexistence in `mzdd`.
    pub fn on_continuity_disconnected(&mut self, now_ms: u64, engine: &mut KodoEngine, now_s: f64) {
        self.link.mark_disconnected();
        self.active_wireless_bt_mac = None;
        self.reconnect_policy.on_continuity_disconnected();
        self.audio_nav.on_continuity_disconnected();
        self.pairing_coex.on_continuity_disconnected();
        self.explicit_target.clear_target();
        self.focus.clear_remote_owner_on_continuity_drop();
        self.location.clear_streaming();
        engine.clear_pending_carplay_foreground();
        self.push_hal(HalCommand::SetRadioCoex {
            wifi_priority: false,
        });
        if self.modes.carplay_connected() {
            self.on_carplay_connected(false, now_ms, engine, now_s);
        }
        if let Some(cmd) = self.hud_nav.clear_if_active("continuity_disconnect") {
            self.push_hal(cmd);
        }
        self.push_phone_time(PhoneTimeUpdate::Disconnected);
    }

    pub(super) fn force_local_carplay_teardown(
        &mut self,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.video_watchdog.suppress_stale();
        self.active_wireless_bt_mac = None;
        self.link.clear_session_local();
        self.on_carplay_connected(false, now_ms, engine, now_s);
    }

    pub fn on_carplay_connected(
        &mut self,
        connected: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.on_carplay_connected_inner(connected, false, false, now_ms, engine, now_s);
    }

    fn on_carplay_connected_inner(
        &mut self,
        connected: bool,
        distinct_device: bool,
        target_mismatch: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        if connected && self.is_bt_pairing_active() {
            return;
        }
        let will_be_fresh = connected && (!self.modes.carplay_connected() || distinct_device);
        let night_cmd_slot = will_be_fresh.then(|| self.night_sync.on_carplay_connected());
        let icon_cmd = will_be_fresh
            .then(|| self.oem_icons.command_if_present())
            .flatten();
        let bt_pairing_active = self.is_bt_pairing_active();
        let (_fresh_connect, disconnected_edge) = {
            let mut out = FocusOutboxes {
                continuity: &mut self.outbox_continuity,
                directives: &mut self.outbox_directives,
            };
            if let Some(cmd) = night_cmd_slot {
                out.push_continuity(cmd);
            }
            if let Some(cmd) = icon_cmd {
                out.push_continuity(cmd);
            }
            self.focus.on_carplay_connection_changed(
                connected,
                SessionConnectContext {
                    distinct_device,
                    target_mismatch,
                    bt_pairing_active,
                    clock: FocusClock { now_ms, now_s },
                },
                &mut self.modes,
                engine,
                &mut out,
            )
        };
        if disconnected_edge {
            self.active_wireless_bt_mac = None;
            self.night_sync.on_carplay_disconnected();
            self.location.clear_streaming();
            self.focus.reset_on_carplay_disconnect();
            self.call_timer.clear();
            engine.handle_input(KodoInput::CallTimerSync(None), now_s);
            let out_hal = &mut self.outbox_hal;
            self.audio_nav.reset_focus_on_carplay_disconnect(|cmd| {
                push_bounded(out_hal, cmd, "hal");
            });
            if let Some(cmd) = self.hud_nav.clear_if_active("session_disconnect") {
                self.push_hal(cmd);
            }
        }
    }

    pub fn on_continuity_event(
        &mut self,
        ev: ContinuityEvent,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        match ev {
            ContinuityEvent::Hello { .. } => {
                if !self.link.is_boot_synced() {
                    self.on_continuity_connected();
                }
            }
            ContinuityEvent::SessionState {
                connected,
                device_name,
                wireless,
                bt_mac,
            } => self.handle_session_state(
                SessionStateInput {
                    connected,
                    device_name,
                    wireless,
                    bt_mac,
                },
                now_ms,
                engine,
                now_s,
            ),
            ContinuityEvent::ModesChanged { snapshot } => {
                if let Some(cmd) = self.audio_nav.on_speech_changed(snapshot.speech.is_some()) {
                    self.push_hal(cmd);
                }
                let bt_pairing = self.is_bt_pairing_active();
                let mut out = FocusOutboxes {
                    continuity: &mut self.outbox_continuity,
                    directives: &mut self.outbox_directives,
                };
                self.focus.on_modes_changed(
                    &snapshot,
                    bt_pairing,
                    FocusClock { now_ms, now_s },
                    &mut self.modes,
                    engine,
                    &mut out,
                );
            }
            ContinuityEvent::CallState { call } => {
                let active = matches!(
                    call.status,
                    CallStatus::Active
                        | CallStatus::Dialing
                        | CallStatus::Incoming
                        | CallStatus::Holding
                );
                if let Some(edge_active) = self.audio_nav.on_call_active_changed(active) {
                    self.push_hal(HalCommand::SetAudioFocus {
                        stream: MzdAudioStream::Call,
                        active: edge_active,
                    });
                    self.push_directive(if edge_active {
                        DaemonDirective::PauseNativeUsbAudio
                    } else {
                        DaemonDirective::ResumeNativeUsbAudio
                    });
                }
                self.call_timer.update(&call, now_ms);
                engine.handle_input(
                    KodoInput::CallTimerSync(self.call_timer.elapsed_secs(now_ms)),
                    now_s,
                );
            }
            ContinuityEvent::AltAudioState { active } => {
                if let Some(cmd) = self.audio_nav.on_alt_audio_changed(active) {
                    self.push_hal(cmd);
                }
            }
            ContinuityEvent::RouteGuidance { guidance } => {
                if let Some(cmd) = self.hud_nav.on_route_guidance(&guidance) {
                    self.push_hal(cmd);
                }
            }
            ContinuityEvent::OemIconRequested { .. } => {
                if let Some(cmd) = self.oem_icons.command_if_present() {
                    self.push_continuity(cmd);
                }
            }
            ContinuityEvent::LocationControl { active, mask } => {
                self.location.on_location_control(active, mask);
            }
            ContinuityEvent::RadioPriority { wifi_priority } => {
                if let Some(fwd) = self.pairing_coex.on_radio_priority(wifi_priority, now_ms) {
                    self.push_hal(HalCommand::SetRadioCoex { wifi_priority: fwd });
                }
            }
            ContinuityEvent::DiagDump {
                uptime_ms,
                errors,
                sessions_connected,
                truncated,
                lines,
                ..
            } => {
                gl_log!(
                    "CPRXD_DIAG_DUMP: uptime_ms={uptime_ms} errors={errors} sessions={sessions_connected} lines={} truncated={truncated}",
                    lines.len()
                );
            }
            ContinuityEvent::TimeObservation {
                source,
                valid,
                observed_mono_ms,
                utc_ms,
                utc_offset_min,
                dst_offset_min,
                uncertainty_ms,
            } => {
                self.push_phone_time(PhoneTimeUpdate::Observation(PhoneTimeObservation {
                    source,
                    valid,
                    observed_mono_ms,
                    utc_ms,
                    utc_offset_min,
                    dst_offset_min,
                    uncertainty_ms,
                }));
            }
            ContinuityEvent::NightModeAck { .. }
            | ContinuityEvent::HidSetInputMode { .. }
            | ContinuityEvent::DisableBluetooth { .. } => {}
        }
    }

    fn handle_session_state(
        &mut self,
        state: SessionStateInput,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        if state.connected && self.is_bt_pairing_active() {
            self.active_wireless_bt_mac = None;
            self.link.on_session_state(false);
            self.video_watchdog.suppress_stale();
            self.push_continuity(ContinuityCommand::SetPairingMode { active: true });
            self.push_continuity(ContinuityCommand::DisconnectSession {
                clear_bt_last: false,
                bt_mac: None,
            });
            self.push_phone_time(PhoneTimeUpdate::Disconnected);
            return;
        }
        self.link.on_session_state(state.connected);
        let mut distinct_device = false;
        let mut target_mismatch = false;
        if state.connected {
            let valid_wireless_mac = state
                .wireless
                .then_some(state.bt_mac)
                .flatten()
                .filter(|m| is_valid_bt_mac(m));
            self.active_wireless_bt_mac.clone_from(&valid_wireless_mac);
            self.reconnect_policy.on_session_connected(
                engine.frame().awake && self.is_audio_output_ready(),
                valid_wireless_mac.as_deref(),
            );
            self.video_watchdog.clear_suppression();
            let eval = self
                .explicit_target
                .evaluate_and_record_incoming(state.device_name.as_deref(), now_ms);
            distinct_device = eval.distinct_device;
            match eval.target_match {
                TargetMatch::WrongPhone => {
                    target_mismatch = true;
                }
                TargetMatch::MatchedTarget
                | TargetMatch::AllowedUnverified
                | TargetMatch::NoTarget => {
                    if self.pairing_coex.finish_handoff_on_session_connected() {
                        self.push_hal(HalCommand::SetRadioCoex {
                            wifi_priority: true,
                        });
                    }
                }
            }
        } else {
            self.active_wireless_bt_mac = None;
        }
        if let Some(name) = state.device_name {
            engine.handle_input(
                KodoInput::CarPlayDeviceName(StackStr::from_str_trunc(&name)),
                now_s,
            );
        }
        self.on_carplay_connected_inner(
            state.connected,
            distinct_device,
            target_mismatch,
            now_ms,
            engine,
            now_s,
        );
        if !state.connected {
            if let Some(cmd) = self.hud_nav.clear_if_active("session_disconnect") {
                self.push_hal(cmd);
            }
            self.push_phone_time(PhoneTimeUpdate::Disconnected);
        }
    }
}
