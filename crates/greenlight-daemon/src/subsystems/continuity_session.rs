// SPDX-License-Identifier: GPL-3.0-or-later
//! `/run/cprxd/control.sock` Continuity lifecycle (`on_continuity_connected`,
//! `on_continuity_disconnected`), [`ContinuityEvent`] dispatch, and CarPlay attach/detach
//! coordination across `GuestSubsystems`'s owned sub-controllers.

use super::buttons::DaemonDirective;
use super::explicit_target::{ActiveCarPlayTransport, ConnectedSessionUpdate, TargetMatch};
use super::focus::{FocusClock, FocusOutboxes, SessionConnectContext};
use super::reconnect::is_valid_bt_mac;
use super::{GuestSubsystems, push_bounded};
use crate::clock_sync::{PhoneTimeObservation, PhoneTimeUpdate};
use greenlight_carplay::{CallStatus, ContinuityCommand, ContinuityEvent, Entity};
use greenlight_kodo::state::{CarPlaySessionIdentity, KodoEngine, KodoInput, StackStr};
use mzd_protocol::HalCommand;

struct SessionStateInput {
    connected: bool,
    device_name: Option<String>,
    wireless: bool,
    bt_mac: Option<String>,
}

impl GuestSubsystems {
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

    fn sync_engine_session_identity(&self, engine: &mut KodoEngine) {
        let identity = match self.active_session.transport() {
            ActiveCarPlayTransport::None => CarPlaySessionIdentity::Unknown,
            ActiveCarPlayTransport::WiredUsb => CarPlaySessionIdentity::WiredUsb,
            ActiveCarPlayTransport::Wireless { bt_mac } => CarPlaySessionIdentity::Wireless {
                bt_mac: bt_mac.as_deref().map(StackStr::from_str_trunc),
            },
        };
        engine.set_carplay_session_identity(identity);
    }

    /// Handle EOF/drop on `/run/cprxd/control.sock` (e.g. `cprxd` restart): clear active
    /// CarPlay session state and immediately restore balanced Wi-Fi/BT radio coexistence in `mzdd`.
    pub fn on_continuity_disconnected(&mut self, now_ms: u64, engine: &mut KodoEngine, now_s: f64) {
        self.link.mark_disconnected();
        self.active_session.clear();
        self.sync_engine_session_identity(engine);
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
        self.active_session.clear();
        self.sync_engine_session_identity(engine);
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
        let was_connected = self.modes.carplay_connected();
        let replaced_distinct_device = connected && was_connected && distinct_device;
        if replaced_distinct_device {
            // Drop the displaced phone's Controller-owned app states before reconciling focus
            // for the replacement phone so stale PhoneCall/Speech borrows do not leak across peers.
            if self.modes.phone_call_owner() == Some(Entity::Controller) {
                let _ = self.modes.set_phone_call(None);
            }
            if self.modes.speech_state().map(|s| s.entity) == Some(Entity::Controller) {
                let _ = self.modes.set_speech(None);
            }
            if self.modes.turn_by_turn_owner() == Some(Entity::Controller) {
                let _ = self.modes.set_turn_by_turn(None);
            }
        }
        let will_be_fresh = connected && (!was_connected || distinct_device);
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
            self.active_session.clear();
            self.sync_engine_session_identity(engine);
            self.night_sync.on_carplay_disconnected();
            self.location.clear_streaming();
            self.focus.reset_on_carplay_disconnect();
            self.call_timer.clear();
            engine.handle_input(KodoInput::CallTimerSync(None), now_s);
            let out_hal = &mut self.outbox_hal;
            let was_voice_or_call = self.audio_nav.reset_focus_on_carplay_disconnect(|cmd| {
                push_bounded(out_hal, cmd, "hal");
            });
            if was_voice_or_call {
                self.push_directive(DaemonDirective::ResumeNativeUsbAudio);
            }
            if let Some(cmd) = self.hud_nav.clear_if_active("session_disconnect") {
                self.push_hal(cmd);
            }
        } else if replaced_distinct_device {
            // Disconnect-free 2-phone takeover: drop the previous phone's call/speech/nav focus,
            // call timer, and HUD turn so stale state never leaks into the replacement session.
            self.call_timer.clear();
            engine.handle_input(KodoInput::CallTimerSync(None), now_s);
            let out_hal = &mut self.outbox_hal;
            let was_voice_or_call = self.audio_nav.reset_focus_on_carplay_disconnect(|cmd| {
                push_bounded(out_hal, cmd, "hal");
            });
            if was_voice_or_call {
                self.push_directive(DaemonDirective::ResumeNativeUsbAudio);
            }
            if let Some(cmd) = self.hud_nav.clear_if_active("distinct_device_takeover") {
                self.push_hal(cmd);
            }
        }
    }

    fn apply_transient_audio_interruption_edge(&mut self, interruption_edge: Option<bool>) {
        if let Some(edge_active) = interruption_edge {
            self.push_directive(if edge_active {
                DaemonDirective::PauseNativeUsbAudio
            } else {
                DaemonDirective::ResumeNativeUsbAudio
            });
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
                let speech_now = snapshot
                    .speech
                    .is_some_and(|s| s.entity == Entity::Controller);
                let phone_call_now = snapshot.phone_call == Some(Entity::Controller);
                let out_hal = &mut self.outbox_hal;
                let interruption_edge =
                    self.audio_nav
                        .on_modes_audio_changed(speech_now, phone_call_now, |cmd| {
                            push_bounded(out_hal, cmd, "hal");
                        });
                self.apply_transient_audio_interruption_edge(interruption_edge);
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
                let out_hal = &mut self.outbox_hal;
                let interruption_edge = self
                    .audio_nav
                    .on_call_state_changed(active, |cmd| push_bounded(out_hal, cmd, "hal"));
                self.apply_transient_audio_interruption_edge(interruption_edge);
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
            self.active_session.clear();
            self.sync_engine_session_identity(engine);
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

        let was_session_active = self.link.is_session_active() && self.modes.carplay_connected();
        self.link.on_session_state(state.connected);

        if !state.connected {
            self.active_session.clear();
            self.sync_engine_session_identity(engine);
            if let Some(name) = state.device_name {
                engine.handle_input(
                    KodoInput::CarPlayDeviceName(StackStr::from_str_trunc(&name)),
                    now_s,
                );
            }
            self.on_carplay_connected_inner(false, false, false, now_ms, engine, now_s);
            if let Some(cmd) = self.hud_nav.clear_if_active("session_disconnect") {
                self.push_hal(cmd);
            }
            self.push_phone_time(PhoneTimeUpdate::Disconnected);
            return;
        }

        let valid_wireless_mac = state
            .wireless
            .then_some(state.bt_mac)
            .flatten()
            .filter(|m| is_valid_bt_mac(m));
        let transition = self.active_session.classify_incoming(
            was_session_active,
            state.wireless,
            valid_wireless_mac.as_deref(),
            state.device_name.as_deref(),
        );
        if transition == ConnectedSessionUpdate::SameSessionRefresh {
            self.handle_same_session_identity_refresh(
                state.device_name,
                valid_wireless_mac,
                now_ms,
                engine,
                now_s,
            );
            return;
        }

        self.active_session.set_new(
            state.wireless,
            valid_wireless_mac.clone(),
            state.device_name.as_deref(),
        );
        self.sync_engine_session_identity(engine);
        self.reconnect_policy
            .on_session_connected(self.is_audio_output_ready(), valid_wireless_mac.as_deref());
        self.video_watchdog.clear_suppression();
        let eval = self.explicit_target.evaluate_and_record_incoming(
            state.device_name.as_deref(),
            valid_wireless_mac.as_deref(),
            !state.wireless,
            now_ms,
        );
        let distinct_device =
            eval.distinct_device || transition == ConnectedSessionUpdate::DistinctSession;
        let target_mismatch = match eval.target_match {
            TargetMatch::WrongPhone => true,
            TargetMatch::MatchedTarget | TargetMatch::AllowedUnverified | TargetMatch::NoTarget => {
                if self.pairing_coex.finish_handoff_on_session_connected() {
                    self.push_hal(HalCommand::SetRadioCoex {
                        wifi_priority: true,
                    });
                }
                false
            }
        };
        if let Some(name) = state.device_name {
            engine.handle_input(
                KodoInput::CarPlayDeviceName(StackStr::from_str_trunc(&name)),
                now_s,
            );
        }
        self.on_carplay_connected_inner(
            true,
            distinct_device,
            target_mismatch,
            now_ms,
            engine,
            now_s,
        );
    }

    fn handle_same_session_identity_refresh(
        &mut self,
        device_name: Option<String>,
        valid_wireless_mac: Option<String>,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        let prev_mac = self
            .active_session
            .transport()
            .wireless_bt_mac()
            .map(str::to_string);
        let changed = self
            .active_session
            .enrich_same_session(valid_wireless_mac, device_name.as_deref());
        let effective_mac = self
            .active_session
            .transport()
            .wireless_bt_mac()
            .map(str::to_string);
        self.sync_engine_session_identity(engine);
        self.reconnect_policy
            .on_session_identity_refreshed(effective_mac.as_deref());
        let matched_deferred_target = self.explicit_target.record_session_identity_refresh(
            device_name.as_deref(),
            effective_mac.as_deref(),
            now_ms,
        );
        if let Some(ref name) = device_name {
            engine.handle_input(
                KodoInput::CarPlayDeviceName(StackStr::from_str_trunc(name)),
                now_s,
            );
        }
        gl_log!(
            "CARPLAY_SESSION_IDENTITY_REFRESH: changed={} prev_bt_mac={} bt_mac={} device='{}' pending_fg={} deferred_target_matched={}",
            changed,
            prev_mac.as_deref().unwrap_or("<none>"),
            effective_mac.as_deref().unwrap_or("<none>"),
            device_name.as_deref().unwrap_or("<unnamed>"),
            self.focus.is_pending_foreground(),
            matched_deferred_target,
        );
        if matched_deferred_target {
            if self.pairing_coex.finish_handoff_on_session_connected() {
                self.push_hal(HalCommand::SetRadioCoex {
                    wifi_priority: true,
                });
            }
            if self.focus.has_backgrounded_explicit_connect() {
                let bt_pairing_active = self.is_bt_pairing_active();
                let mut out = FocusOutboxes {
                    continuity: &mut self.outbox_continuity,
                    directives: &mut self.outbox_directives,
                };
                self.focus.promote_deferred_explicit_target(
                    bt_pairing_active,
                    FocusClock { now_ms, now_s },
                    &mut self.modes,
                    engine,
                    &mut out,
                );
            }
        }
    }
}
