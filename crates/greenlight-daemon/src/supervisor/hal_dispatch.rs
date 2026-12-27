// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-1 `/run/mzd/hal.sock` event drain and dispatch (VolumeUi, Audio, VehicleSetting, Display,
//! Power, Bluetooth, Tuner, Telemetry, Lifecycle, GNSS, TimeObservation, Warnings).

use super::FrameClock;
use super::bt_pairing::{BtEventInput, bt_devices_to_cached};
use super::ctx::SupervisorCtx;
use super::vehicle_echo::send_hal_cmd_tracked;
use crate::maps::MapRuntime;
use crate::mzd_adapter::{
    mzd_lifecycle_to_kodo_ui, mzd_usb_bundle_to_kodo_ui, mzd_volume_ui_to_kodo_input,
};
use crate::pairing::{apply_bt_ssp_to_kodo, clear_bt_ssp_in_kodo};
use crate::subsystems::GnssMapsAction;
use greenlight_kodo::state::{KodoEngine, KodoInput, StackStr};
use greenlight_maps::{GeoCoord, GpsFix};
use mzd_protocol::{
    AudioStream as MzdAudioStream, BluetoothDevice, HalCommand, HalEvent, HalFrame, IgnitionState,
    PowerPhase, RadioBand, StateSnapshot, VehicleSettingKey as MzdVehicleSettingKey,
};
use std::time::Instant;

/// Route a [`GnssMapsAction`] from Layer-1 `HalEvent::GnssFix` into `MapRuntime` (when spawned)
/// or directly into `KodoEngine` during early boot so native Maps stays live from Frame 1.
pub(super) fn apply_gnss_maps_action(
    action: GnssMapsAction,
    map_rt: &mut Option<MapRuntime>,
    engine: &mut KodoEngine,
    elapsed_s: f64,
) {
    match action {
        GnssMapsAction::Fix {
            lat_deg,
            lon_deg,
            heading_deg,
            speed_mps,
            horizontal_accuracy_m,
            timestamp_ms,
        } => {
            if let Some(ref mut rt) = *map_rt
                && let Some(coord) = GeoCoord::new(lat_deg, lon_deg)
                && let Ok(fix) = GpsFix::new(
                    coord,
                    speed_mps,
                    heading_deg,
                    horizontal_accuracy_m,
                    timestamp_ms,
                )
            {
                let _ = rt.on_gps_fix(fix, engine, elapsed_s);
            } else {
                engine.handle_input(
                    KodoInput::MapGpsFix {
                        lat_deg,
                        lon_deg,
                        heading_deg,
                        speed_mps,
                    },
                    elapsed_s,
                );
            }
        }
        GnssMapsAction::Lost => {
            if let Some(ref mut rt) = *map_rt {
                rt.on_gps_lost(engine, elapsed_s);
            } else {
                engine.handle_input(KodoInput::MapGpsLost, elapsed_s);
            }
        }
        GnssMapsAction::None => {}
    }
}

struct HalPowerFields {
    acc_on: bool,
    stealth_dark: bool,
    quiescing: bool,
    power_phase: PowerPhase,
    ignition: IgnitionState,
    battery_mv: Option<u16>,
}

struct HalBluetoothFields {
    adapter_name: String,
    discoverable: bool,
    remaining_s: u16,
    bt_ready: bool,
    devices: Vec<BluetoothDevice>,
    fault: Option<String>,
}

impl SupervisorCtx {
    /// Step 5c: Drain binary `/run/mzd/hal.sock` frames (`Hello`, `Event`, `Ack`).
    pub(super) fn drain_and_dispatch_hal(&mut self, clock: FrameClock, snap: &StateSnapshot) {
        self.mzd.drain_hal(&mut self.scratch.hal_batch);
        let mzd_connected_now = self.mzd.is_connected();
        if self.hal.was_mzd_connected && !mzd_connected_now {
            self.motion.ignition_observed = false;
            self.engine
                .handle_input(KodoInput::ClearVehicleWarnings, clock.elapsed_s);
        }
        self.hal.was_mzd_connected = mzd_connected_now;
        let mut batch = std::mem::take(&mut self.scratch.hal_batch);
        for frame in batch.drain(..) {
            match frame {
                HalFrame::Hello(hello) => self.handle_hal_hello(*hello, clock),
                HalFrame::Event(ev) => self.handle_hal_event(ev, snap, clock),
                HalFrame::Ack { id, ack } => self.handle_hal_ack(id, &ack, snap, clock),
                HalFrame::Command { .. } => {}
            }
        }
        self.scratch.hal_batch = batch;
    }

    fn handle_hal_event(&mut self, ev: HalEvent, snap: &StateSnapshot, clock: FrameClock) {
        match ev {
            HalEvent::VolumeUi(ui) => {
                if ui.max_level > 0 {
                    self.display_cache.last_max_vol = ui.max_level;
                }
                self.display_cache.last_latched_mzd_stream = Some(ui.latched_stream);
                self.engine
                    .handle_input(mzd_volume_ui_to_kodo_input(ui), clock.elapsed_s);
                if matches!(ui.display_stream, MzdAudioStream::Nav) {
                    self.subsys.on_nav_volume_ui(ui.level, ui.max_level);
                }
            }
            HalEvent::Audio {
                bose_amp,
                max_volume,
                eq,
                ..
            } => {
                if max_volume > 0 {
                    self.display_cache.last_max_vol = max_volume;
                }
                self.subsys.on_bose_amp_changed(bose_amp, clock.now_ms);
                if self.vehicle_echo_guard.apply_hal_audio(
                    &mut self.vehicle_state,
                    bose_amp,
                    eq,
                    Instant::now(),
                ) {
                    self.engine.handle_input(
                        KodoInput::VehicleCapabilitiesUpdated(self.vehicle_state),
                        clock.elapsed_s,
                    );
                }
            }
            HalEvent::VehicleSetting { key_id, key, value } => {
                let resolved = if key_id != MzdVehicleSettingKey::Custom {
                    key_id
                } else {
                    MzdVehicleSettingKey::from_key_str(&key)
                };
                if self.vehicle_echo_guard.apply_hal_vehicle_setting(
                    &mut self.vehicle_state,
                    resolved,
                    &value,
                    Instant::now(),
                ) {
                    self.engine.handle_input(
                        KodoInput::VehicleCapabilitiesUpdated(self.vehicle_state),
                        clock.elapsed_s,
                    );
                }
            }
            HalEvent::YieldDrmMaster {
                reason,
                deadline_ms,
            } => self.handle_hal_yield_drm(reason, deadline_ms, clock.now),
            HalEvent::ShutdownRequested {
                reason,
                deadline_ms,
            } => self.handle_hal_shutdown(reason, deadline_ms, clock),
            HalEvent::Display {
                scrim_alpha,
                screen_off,
                ..
            } => {
                if scrim_alpha != self.display_cache.last_scrim {
                    self.display_cache.last_scrim = scrim_alpha;
                    self.engine.handle_input(
                        KodoInput::SetNightScrim(f32::from(self.display_cache.last_scrim) / 255.0),
                        clock.elapsed_s,
                    );
                }
                self.apply_screen_off_observation(screen_off, snap, clock);
            }
            HalEvent::Power {
                acc_on,
                stealth_dark,
                quiescing,
                power_phase,
                ignition,
                battery_mv,
                ..
            } => self.handle_hal_power(
                HalPowerFields {
                    acc_on,
                    stealth_dark,
                    quiescing,
                    power_phase,
                    ignition,
                    battery_mv,
                },
                snap,
                clock,
            ),
            HalEvent::Bluetooth {
                adapter_name,
                discoverable,
                remaining_s,
                bt_ready,
                devices,
                fault,
                ..
            } => self.handle_hal_bluetooth(
                HalBluetoothFields {
                    adapter_name,
                    discoverable,
                    remaining_s,
                    bt_ready,
                    devices,
                    fault,
                },
                clock,
            ),
            other => self.handle_hal_telemetry_event(other, snap, clock),
        }
    }

    fn handle_hal_telemetry_event(
        &mut self,
        ev: HalEvent,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) {
        match ev {
            HalEvent::Tuner {
                band: RadioBand::Fm,
                freq_khz,
                station,
                radio_text,
                pty,
                stereo,
                ..
            } => {
                let prev_freq = (self.engine.frame().tuned_freq * 1000.0).round() as u32;
                if prev_freq != freq_khz {
                    self.engine.set_tuned_freq_silent(freq_khz);
                    self.engine.clear_live_rds();
                }
                if station.is_some() || radio_text.is_some() || pty.is_some() {
                    self.engine.set_live_rds(
                        freq_khz,
                        station.as_deref(),
                        pty.as_deref(),
                        radio_text.as_deref(),
                        stereo,
                    );
                }
            }
            HalEvent::BtSspRequest {
                address,
                name,
                passkey,
            } => {
                self.bt.pending_ssp_addr = Some(address);
                apply_bt_ssp_to_kodo(&mut self.engine, &name, passkey, clock.elapsed_s);
            }
            HalEvent::BtSspCleared => {
                self.bt.pending_ssp_addr = None;
                clear_bt_ssp_in_kodo(&mut self.engine, clock.elapsed_s);
            }
            HalEvent::Vehicle {
                speed_kph_x10,
                gear,
                parking_brake,
                ..
            } => {
                if speed_kph_x10 != self.motion.last_speed_kph_x10
                    || gear != self.motion.last_vehicle_gear
                    || parking_brake != self.motion.last_parking_brake
                {
                    self.motion.last_speed_kph_x10 = speed_kph_x10;
                    self.motion.last_vehicle_gear = gear;
                    self.motion.last_parking_brake = parking_brake;
                    self.engine.handle_input(
                        KodoInput::VehicleMotionUpdated {
                            speed_kph_x10,
                            gear,
                            parking_brake,
                        },
                        clock.elapsed_s,
                    );
                    self.sync_maint_cluster();
                }
            }
            HalEvent::EnergyEconomy(ev) => {
                self.engine
                    .handle_input(KodoInput::EnergyEconomyUpdated(ev), clock.elapsed_s);
            }
            HalEvent::Maintenance(ev) => {
                self.engine
                    .handle_input(KodoInput::MaintenanceUpdated(ev), clock.elapsed_s);
                self.sync_maint_cluster();
            }
            HalEvent::Powertrain(pt) => {
                let has_odo = pt.odometer_km.is_some();
                self.engine
                    .handle_input(KodoInput::PowertrainUpdated(pt), clock.elapsed_s);
                if has_odo {
                    self.sync_maint_cluster();
                }
            }
            HalEvent::Lifecycle {
                storage: backing,
                can_uninstall,
                first_boot_notice,
                interlock_block,
                ..
            } => {
                let mut ui = mzd_lifecycle_to_kodo_ui(
                    snap,
                    backing,
                    can_uninstall,
                    first_boot_notice,
                    interlock_block,
                );
                if self.motion.last_speed_kph_x10 > ui.speed_kph_x10 {
                    ui.speed_kph_x10 = self.motion.last_speed_kph_x10;
                    ui.vehicle_parked = false;
                }
                self.engine
                    .handle_input(KodoInput::SystemLifecycleUpdated(ui), clock.elapsed_s);
            }
            HalEvent::UsbBundleReady(info) => {
                let ui = mzd_usb_bundle_to_kodo_ui(&info);
                gl_log!(
                    "MZD_USB_BUNDLE: present={} label='{}' can_install={}",
                    info.present,
                    info.display_label(),
                    info.can_install
                );
                self.engine
                    .handle_input(KodoInput::UsbOsBundleChanged(ui), clock.elapsed_s);
            }
            HalEvent::GnssFix(obs) => {
                let action = self.subsys.on_gnss_fix(&obs, clock.now_ms);
                apply_gnss_maps_action(action, &mut self.map_rt, &mut self.engine, clock.elapsed_s);
            }
            HalEvent::TimeObservation(obs) => {
                let fresh_snap = self.mzd.read_state();
                let hal_mono_ms = fresh_snap.is_valid_header().then_some(fresh_snap.mono_ms);
                if self
                    .clock_sync
                    .on_hal_time_observation(obs, clock.now_ms, hal_mono_ms)
                {
                    self.clock_sync.sync_if_needed(clock.now_ms);
                }
            }
            HalEvent::VehicleWarnings(ev) => {
                self.engine
                    .handle_input(KodoInput::VehicleWarningsUpdated(ev), clock.elapsed_s);
            }
            HalEvent::SafetyAndAdas(ev) => {
                self.engine
                    .handle_input(KodoInput::SafetyAdasUpdated(ev), clock.elapsed_s);
            }
            HalEvent::BodyLightingWipers(ev) => {
                self.engine
                    .handle_input(KodoInput::BodyLightingWipersUpdated(ev), clock.elapsed_s);
            }
            _ => {}
        }
    }

    fn handle_hal_power(&mut self, pwr: HalPowerFields, snap: &StateSnapshot, clock: FrameClock) {
        if pwr.battery_mv.is_some() && pwr.battery_mv != self.display_cache.last_battery_mv {
            self.display_cache.last_battery_mv = pwr.battery_mv;
            self.engine.handle_input(
                KodoInput::BatteryVoltageUpdated(self.display_cache.last_battery_mv),
                clock.elapsed_s,
            );
        }
        if !self.motion.ignition_observed || pwr.ignition != self.motion.last_ignition {
            self.motion.ignition_observed = true;
            self.motion.last_ignition = pwr.ignition;
            self.engine.handle_input(
                KodoInput::IgnitionStateChanged(pwr.ignition),
                clock.elapsed_s,
            );
            self.sync_maint_cluster();
        }
        let (wake_opt, clear_screen_off) = self.power_sync.on_power_event(
            pwr.acc_on,
            pwr.stealth_dark,
            pwr.quiescing,
            pwr.power_phase,
            snap,
        );
        self.subsys
            .set_audio_output_ready(self.power_sync.is_power_awake());
        if wake_opt == Some(true) {
            self.subsys
                .maybe_recover_carplay_after_cancelled_quiesce(self.engine.frame().pairing_active);
        }
        if let Some(awake) = wake_opt {
            self.apply_wake_sleep_now(awake, snap, clock);
        }
        if clear_screen_off {
            let _ = send_hal_cmd_tracked(
                &mut self.mzd,
                &mut self.hal.ack_tracker,
                HalCommand::SetScreenOff { off: false },
            );
        }
    }

    fn handle_hal_bluetooth(&mut self, bt: HalBluetoothFields, clock: FrameClock) {
        if self.bt.boot_cache.should_preserve_cached_on_bt_event(
            &bt.devices,
            bt.discoverable,
            bt.bt_ready,
            bt.fault.as_deref(),
            self.boot.boot_t.elapsed(),
            self.subsys.modes.carplay_connected(),
        ) {
            self.engine.set_pairing_state(
                bt.discoverable,
                f32::from(bt.remaining_s),
                false,
                bt.adapter_name.trim(),
            );
            let fault_val = bt.fault.as_deref().map(StackStr::from_str_trunc);
            self.engine
                .handle_input(KodoInput::CarPlayFault(fault_val), clock.elapsed_s);
            return;
        }
        let outcome = self.bt.pairing.on_bt_event(
            BtEventInput {
                adapter_name: &bt.adapter_name,
                discoverable: bt.discoverable,
                remaining_s: bt.remaining_s,
                devices: &bt.devices,
                fault: bt.fault.as_deref(),
            },
            clock,
            &mut self.subsys,
            &mut self.engine,
        );
        if outcome.new_phone_paired {
            if let Some(ref mac) = outcome.paired_mac {
                self.bt.active_connect_mac = Some(mac.clone());
            }
            gl_log!(
                "BT_NEW_PHONE_PAIRED: devices={} discoverable={} mac={} name='{}'",
                bt.devices.len(),
                bt.discoverable,
                outcome.paired_mac.as_deref().unwrap_or("<unknown>"),
                outcome.paired_name.as_deref().unwrap_or("<unnamed>")
            );
        }
        self.bt.devices = bt.devices;
        if !self.boot.acc_on_reveal_emitted
            && !self.engine.frame().awake
            && !self.bt.devices.is_empty()
        {
            self.engine.arm_boot_veil_for_wake();
        }
        if self.bt.boot_cache.should_sync_disk_cache(
            bt.bt_ready,
            bt.fault.as_deref(),
            &self.bt.devices,
        ) {
            let prev_primary = self
                .storage
                .settings()
                .cached_paired_devices
                .first()
                .map(|d| d.name.clone());
            let next_cached = bt_devices_to_cached(
                &self.bt.devices,
                self.subsys.last_carplay_device(),
                prev_primary.as_deref(),
            );
            let _ = self.storage.sync_cached_paired_devices(&next_cached);
        }
    }
}
