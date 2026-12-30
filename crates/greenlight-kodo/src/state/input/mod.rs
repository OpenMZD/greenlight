//! Zero-alloc hardware Commander, Touch, Audio, Maps, and Vehicle HAL input dispatch.

mod vehicle_events;
mod volume_and_maps;

use super::{
    AudioStream, ConfirmKind, HOME_STOP_CARPLAY, KodoAction, KodoEngine, KodoInput,
    ReverseExitPhase, Screen, SettingCategoryId, SettingsZone, StackStr, StandbyMode,
};

impl KodoEngine {
    /// Processes a single hardware Commander, Touch, or Car HAL input with zero heap allocations.
    pub fn handle_input(&mut self, input: KodoInput, now_s: f64) {
        self.maybe_reveal_on_cold_input(&input);
        match input {
            KodoInput::CommanderRotate(delta) => self.cmd_rotate(delta as i32),
            KodoInput::KeyPress(key) => self.handle_key(key),
            KodoInput::KeyRelease(_) => {}
            KodoInput::ToggleReturnFromCarPlay => self.return_from_carplay_stateful(),
            KodoInput::Touch { kind, x, y } => self.handle_touch(kind, x, y, now_s),
            KodoInput::ReverseChanged { engaged } => self.handle_reverse_changed(engaged),
            KodoInput::IlluminationChanged { day_mode } => self.handle_illumination(day_mode),
            KodoInput::SteeringAngleDeg(deg) => self.handle_steering_angle(deg),
            KodoInput::CameraSignalChanged(live) => self.set_reverse_camera_signal(live, false),
            KodoInput::ReverseCameraSignal { locked, warming_up } => {
                self.set_reverse_camera_signal(locked, warming_up);
            }
            KodoInput::CarPlayConnected(connected) => self.handle_carplay_connected(connected),
            KodoInput::CarPlayDeviceName(name) => self.handle_carplay_device_name(name),
            KodoInput::CarPlayFault(fault) => self.handle_carplay_fault(fault),
            KodoInput::SspConfirmRequest {
                device_name,
                passkey,
            } => self.open_confirm(ConfirmKind::SspPasskey {
                passkey,
                device_name,
            }),
            KodoInput::SspConfirmCleared => self.handle_ssp_confirm_cleared(),
            KodoInput::WakeSleep { awake } => self.set_awake(awake),
            KodoInput::ScreenOffChanged { off } => self.screen_curtain.set_off(off),
            KodoInput::ActiveAudioStreamChanged(stream) => self.handle_active_audio_stream(stream),
            KodoInput::ExternalAudioRms(rms) => self.handle_external_audio_rms(rms),
            KodoInput::ClockSync {
                hour_24,
                minute,
                date_label,
                clock_valid,
                outside_temp_f,
            } => self.handle_clock_sync(hour_24, minute, date_label, clock_valid, outside_temp_f),
            KodoInput::SetTone(tone) => self.tone = tone,
            KodoInput::SetAudioSource(src) => self.set_audio_source(src),
            KodoInput::GoScreen(scr) => self.handle_go_screen_input(scr),
            KodoInput::SetNightScrim(alpha) => self.handle_set_night_scrim(alpha),
            KodoInput::CallTimerSync(secs) => self.handle_call_timer_sync(secs),
            KodoInput::VolumeUiSync {
                display_stream,
                latched_stream,
                level,
                music_muted,
                show_overlay,
                is_user_mute,
            } => self.apply_volume_ui_sync(
                display_stream,
                latched_stream,
                level,
                music_muted,
                show_overlay,
                is_user_mute,
            ),
            KodoInput::MapPackChanged {
                loaded,
                region,
                center_lat,
                center_lon,
            } => self.handle_map_pack_changed(loaded, region, center_lat, center_lon),
            KodoInput::MapGpsFix {
                lat_deg,
                lon_deg,
                heading_deg,
                speed_mps,
            } => self.handle_map_gps_fix(lat_deg, lon_deg, heading_deg, speed_mps),
            KodoInput::MapGpsLost => self.handle_map_gps_lost(),
            KodoInput::MapGuidanceUpdated {
                state,
                maneuver,
                distance_to_maneuver_m,
                remaining_distance_m,
                eta_seconds,
                road_name,
                destination_name,
            } => self.handle_map_guidance_updated(
                state,
                maneuver,
                distance_to_maneuver_m,
                remaining_distance_m,
                eta_seconds,
                road_name,
                destination_name,
            ),
            KodoInput::MapSetZoom(z) => self.handle_map_set_zoom(z),
            KodoInput::MapSetOrientation(orient) => self.map.orientation = orient,
            KodoInput::MapRecenter => self.recenter_map(),
            KodoInput::VehicleCapabilitiesUpdated(state) => self.apply_vehicle_capabilities(state),
            KodoInput::FocusSettingsCategory(cat_id) => self.handle_focus_settings_category(cat_id),
            KodoInput::SystemLifecycleUpdated(state) => self.set_system_lifecycle(state),
            KodoInput::UsbOsBundleChanged(bundle) => self.set_usb_os_bundle(bundle),
            KodoInput::VehicleSpeedChanged(speed_kph_x10) => {
                self.set_vehicle_speed_kph_x10(speed_kph_x10);
            }
            KodoInput::CarPlayVideoReady(ready) => self.handle_carplay_video_ready(ready),
            KodoInput::RightEdgeLuma(luma) => self.handle_right_edge_luma(luma),
            KodoInput::EnergyEconomyUpdated(ev) => self.handle_energy_economy_updated(ev),
            KodoInput::MaintenanceUpdated(ev) => self.handle_maintenance_updated(ev),
            KodoInput::PowertrainUpdated(pt) => self.handle_powertrain_updated(pt),
            KodoInput::BatteryVoltageUpdated(mv) => self.vehicle_app.tel.battery_mv = mv,
            KodoInput::UtcDayUpdated(day) => self.handle_utc_day_updated(day),
            KodoInput::RecentDrivesLoaded { entries, len } => {
                self.handle_recent_drives_loaded(entries, len);
            }
            KodoInput::MaintenanceSchedulesLoaded(sched) => {
                self.handle_maintenance_schedules_loaded(sched);
            }
            KodoInput::MaintenanceResetConfirmed => self.vehicle_app.maint_reset_wave = 1.0,
            KodoInput::OilMonitorModeReverted(prev) => self.handle_oil_monitor_mode_reverted(prev),
            KodoInput::VehicleMotionUpdated {
                speed_kph_x10,
                gear,
                parking_brake,
            } => self.handle_vehicle_motion_updated(speed_kph_x10, gear, parking_brake),
            KodoInput::IgnitionStateChanged(ignition) => {
                self.handle_ignition_state_changed(ignition)
            }
            KodoInput::VehicleWarningsUpdated(ev) => self.apply_vehicle_warnings(ev),
            KodoInput::SafetyAdasUpdated(ev) => self.apply_safety_adas(ev),
            KodoInput::BodyLightingWipersUpdated(ev) => self.apply_body_lighting_wipers(ev),
            KodoInput::VehicleDynamicsUpdated(ev) => self.handle_vehicle_dynamics_updated(ev),
            KodoInput::ClearVehicleWarnings => self.clear_vehicle_warnings(),
            KodoInput::DevSyncConfigSnapshot(snap) => self.handle_dev_sync_config_snapshot(snap),
            KodoInput::DevWifiSetupUpdate(upd) => self.handle_dev_wifi_setup_update(upd),
            KodoInput::DevUploadStatusUpdate(upd) => self.handle_dev_upload_status_update(upd),
            KodoInput::DevLiveSshUpdate(upd) => self.handle_dev_live_ssh_update(upd),
            KodoInput::DevSshAuthPrompt {
                request_id,
                is_ca_cert,
                key_type,
                fingerprint,
                principal_hint,
            } => self.handle_dev_ssh_auth_prompt(super::DevSshAuthPromptUi {
                request_id,
                is_ca_cert,
                key_type,
                fingerprint,
                principal_hint,
            }),
            KodoInput::DevSshAuthPromptDismissed { request_id } => {
                self.handle_dev_ssh_auth_prompt_dismissed(request_id);
            }
        }

        // Keep discrete & immediate fields (especially 0ms Reverse rev_w and 1:1 touch drag) live right away.
        self.sync_frame_immediate();
    }

    /// Never swallow early driver interaction or First-IDR CarPlay attach while Frame-0 cold
    /// reveal is armed: begin the ~300 ms First Breath reveal immediately (#43).
    fn maybe_reveal_on_cold_input(&mut self, input: &KodoInput) {
        if !self.sleep.is_cold_boot_reveal_armed() {
            return;
        }
        let triggers_reveal = matches!(
            input,
            KodoInput::CommanderRotate(_)
                | KodoInput::KeyPress(_)
                | KodoInput::Touch { .. }
                | KodoInput::GoScreen(_)
                | KodoInput::ToggleReturnFromCarPlay
                | KodoInput::SspConfirmRequest { .. }
                | KodoInput::UsbOsBundleChanged(Some(_))
                | KodoInput::CarPlayConnected(true)
                | KodoInput::VehicleWarningsUpdated(_)
                | KodoInput::BodyLightingWipersUpdated(_)
        );
        if !triggers_reveal {
            return;
        }
        // Only lift cold-boot reveal on warning events when a Critical warning is actually
        // asserting; non-critical/clear frames keep pure-black Frame 0 untouched.
        let should_reveal = match input {
            KodoInput::VehicleWarningsUpdated(ev) => {
                let mut next = self.warnings.raw_vehicle;
                if ev.valid_mask == 0 {
                    next = mzd_protocol::VehicleWarningsEvent::default();
                } else {
                    next.merge_from(ev);
                }
                let mask = super::warnings::compute_active_warning_mask(
                    &next,
                    &self.warnings.raw_safety_adas,
                    &self.warnings.raw_body_lighting,
                );
                super::warnings::first_unacked_critical(mask, self.warnings.critical_acked_mask)
                    .is_some()
            }
            KodoInput::BodyLightingWipersUpdated(ev) => {
                let mut next = self.warnings.raw_body_lighting;
                if ev.valid_mask == 0 {
                    next = mzd_protocol::BodyLightingWipersEvent::default();
                } else {
                    next.merge_from(ev);
                }
                let mask = super::warnings::compute_active_warning_mask(
                    &self.warnings.raw_vehicle,
                    &self.warnings.raw_safety_adas,
                    &next,
                );
                super::warnings::first_unacked_critical(mask, self.warnings.critical_acked_mask)
                    .is_some()
            }
            _ => true,
        };
        if should_reveal {
            self.begin_cold_boot_reveal();
        }
    }

    fn handle_illumination(&mut self, day_mode: bool) {
        let prev_eff = self.effective_day_mode();
        self.day_mode = day_mode;
        let new_eff = self.effective_day_mode();
        if new_eff != prev_eff {
            self.push_action(KodoAction::SetDayMode(new_eff));
        }
    }

    fn handle_steering_angle(&mut self, deg: f32) {
        if deg.is_finite() {
            self.reverse.steer_deg = deg.clamp(-32.0, 32.0);
            self.reverse.has_live_steering = true;
        }
    }

    fn handle_carplay_device_name(&mut self, name: StackStr<32>) {
        if !name.is_empty() {
            self.bt.carplay_device_name = name;
            if self.carplay_live
                && matches!(
                    self.bt.session_identity,
                    super::CarPlaySessionIdentity::Wireless { .. }
                )
            {
                self.record_active_wireless_carplay_as_preferred();
            }
            self.rebuild_carplay_settings_rows();
        }
    }

    fn handle_external_audio_rms(&mut self, rms: Option<f32>) {
        self.audio.external_audio_rms = rms.map(|v| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        });
    }

    fn handle_clock_sync(
        &mut self,
        hour_24: u8,
        minute: u8,
        date_label: StackStr<24>,
        clock_valid: bool,
        outside_temp_f: Option<i16>,
    ) {
        self.frame.clock.hour_24 = hour_24.min(23);
        self.frame.clock.min = minute.min(59);
        self.frame.clock.date_label = date_label;
        self.frame.clock.valid = clock_valid;
        self.frame.clock.outside_temp_f = outside_temp_f;
    }

    fn handle_set_night_scrim(&mut self, alpha: f32) {
        if alpha.is_finite() {
            self.night_scrim_alpha = alpha.clamp(0.0, 1.0);
        }
    }

    fn handle_call_timer_sync(&mut self, secs: Option<u32>) {
        self.vol.external_call_secs = secs;
        if secs.is_none() {
            self.vol.call_elapsed_s = None;
        }
    }

    fn handle_right_edge_luma(&mut self, luma: Option<u8>) {
        self.vol.right_edge_luma = luma;
        self.update_vol_pearl_target();
    }

    fn handle_carplay_fault(&mut self, fault: Option<StackStr<64>>) {
        self.bt.carplay_fault = fault.filter(|s| !s.is_empty());
        if self.bt.carplay_fault.is_none() {
            return;
        }
        self.bt.connecting_hold = None;
        self.bt.just_paired_hint = false;
        self.cp_launch.pending_foreground = false;
        for d in &mut self.paired_devices {
            d.connecting = false;
        }
        self.rebuild_carplay_settings_rows();
        if self.boot_veil.is_active() {
            self.dismiss_boot_veil_to_home(false, false);
        }
        if self.horizon.is_pairing_open() {
            // Fail loudly: never strand the driver on a blank Pairing Horizon still instructing
            // "On phone: Settings › Bluetooth" with zero CTA and zero error. Exit to Home Stop 0
            // so the amber "CarPlay Unavailable" + fault banner displays immediately.
            let latched = self.bt.pairing;
            self.bt.pairing.clear_silently();
            self.home_idx = HOME_STOP_CARPLAY;
            self.dismiss_pairing_to_home(latched);
            if self.screen != Screen::Reverse && !self.reverse.hw_engaged {
                self.go_screen_silent(Screen::Home);
            }
        }
        if self.screen == Screen::CarPlayStandby && !self.carplay_live {
            self.bt.standby_mode = StandbyMode::Fault;
        }
    }

    fn handle_ssp_confirm_cleared(&mut self) {
        let had_active_ssp = matches!(self.modals.active(), Some(ConfirmKind::SspPasskey { .. }));
        self.modals
            .dismiss_matching(|k| matches!(k, ConfirmKind::SspPasskey { .. }));
        if had_active_ssp {
            self.sync_critical_warning_modal();
        }
    }

    fn handle_active_audio_stream(&mut self, stream: AudioStream) {
        let prev = self.vol.active_stream;
        self.vol.active_stream = stream;
        if !self.live_mode {
            if stream == AudioStream::Phone && prev != AudioStream::Phone {
                self.vol.call_elapsed_s = Some(0.0);
            } else if stream != AudioStream::Phone {
                self.vol.call_elapsed_s = None;
            }
        }
    }

    fn handle_go_screen_input(&mut self, scr: Screen) {
        if scr == Screen::Reverse {
            self.enter_reverse(false);
        } else if !(self.screen == Screen::Reverse && self.reverse.hw_engaged) {
            if scr != Screen::Home && scr != Screen::CarPlay {
                self.disarm_boot_auto_launch();
            }
            // Host-driven programmatic screen sync (e.g. ModeArbitrator / glctl) MUST NOT
            // push FocusCarPlay / ReturnFromCarPlay actions back into DaemonSubsystems.
            self.go_screen_silent(scr);
        }
    }

    fn handle_focus_settings_category(&mut self, cat_id: SettingCategoryId) {
        if !(self.screen == Screen::Reverse && self.reverse.hw_engaged)
            && let Some(idx) = self.category_index(cat_id)
        {
            self.set_cat_idx = idx;
            self.set_row_idx = 0;
            self.set_scroll_idx = 0;
            self.set_zone = SettingsZone::Rail;
            if self.screen == Screen::Settings
                || matches!(
                    self.nav_stack.top(),
                    super::NavRoute::Settings(_)
                        | super::NavRoute::SettingsGroup(_)
                        | super::NavRoute::SettingsWifi
                        | super::NavRoute::SettingsCarPlayWifi
                        | super::NavRoute::SettingsDeveloper
                        | super::NavRoute::SettingsDevWifiQr
                )
            {
                self.modals
                    .dismiss_matching(|k| matches!(k, super::ConfirmKind::ForgetHomeWifi));
                self.abort_dev_wifi_qr_if_active(None);
                self.nav_stack.reset_to(super::NavRoute::Settings(cat_id));
                self.settle_settings_sub_transition();
            }
            self.sync_settings_scroll(true);
        }
    }

    fn handle_carplay_video_ready(&mut self, ready: bool) {
        let prev = self.cp_launch.video_ready;
        self.cp_launch.video_ready = ready;
        if ready && !prev {
            if self.cp_launch.pending_foreground {
                self.cp_launch.pending_foreground = false;
                if self.carplay_live
                    && self.sleep.is_awake()
                    && self.screen != Screen::Reverse
                    && !self.reverse.hw_engaged
                    && !self.bt.pairing.is_active()
                    && !self.modals.is_open()
                    && !self.is_lifecycle_op_blocking_input()
                {
                    if !(self.screen == Screen::Home && self.horizon.is_pairing_open()) {
                        self.stop_pairing_if_active();
                        self.close_device_horizon(false);
                    }
                    self.go_screen_silent(Screen::CarPlay);
                }
            } else if self.screen == Screen::CarPlay
                && self.reverse.exit_phase == ReverseExitPhase::Idle
            {
                self.cp_launch.transition.reset_unblur_for_video_ready();
            } else if self.reverse.exit_phase == ReverseExitPhase::HoldingCarPlay {
                self.reverse.exit_phase = ReverseExitPhase::UnblurringCarPlay;
                self.reverse.exit_elapsed_s = 0.0;
                self.springs.rev_w.snap(0.0);
            }
        } else if !ready && self.screen == Screen::CarPlay {
            self.cp_launch.transition.reset_unblur_if_incomplete();
        }
    }
}
