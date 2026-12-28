// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-1 `/run/mzd/hal.sock` event drain and exhaustive dispatch (VolumeUi, Audio,
//! VehicleSetting, Display, Power, Bluetooth, Tuner, Telemetry, Lifecycle, GNSS,
//! TimeObservation, Warnings).

use super::FrameClock;
use super::bt_pairing::{
    BtDeviceBondedInput, BtEventInput, bt_devices_to_cached, should_preserve_hydrated_bt_cache,
    should_sync_bt_disk_cache,
};
use super::ctx::SupervisorCtx;
use crate::maps::MapRuntime;
use crate::mzd_adapter::{
    mzd_lifecycle_to_kodo_ui, mzd_usb_bundle_to_kodo_ui, mzd_volume_ui_to_kodo_input,
};
use crate::pairing::{apply_bt_ssp_to_kodo, clear_bt_ssp_in_kodo};
use crate::subsystems::GnssMapsAction;
use greenlight_kodo::state::{KodoEngine, KodoInput, StackStr};
use greenlight_maps::{GeoCoord, GpsFix};
use mzd_protocol::{
    AudioEqParam, AudioStream as MzdAudioStream, BluetoothDevice, GuestStorageBacking, HalCommand,
    HalEvent, HalFrame, IgnitionState, InterlockBlock, RadioBand, StateSnapshot,
    VehicleSettingKey as MzdVehicleSettingKey,
};
use std::collections::BTreeMap;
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

/// Incoming Layer-1 `HalEvent::Tuner` fields forwarded to [`apply_hal_tuner_event`].
#[derive(Clone, Copy)]
pub(super) struct HalTunerUpdate<'a> {
    pub(super) band: RadioBand,
    pub(super) freq_khz: u32,
    pub(super) station: Option<&'a str>,
    pub(super) radio_text: Option<&'a str>,
    pub(super) pty: Option<&'a str>,
    pub(super) stereo: bool,
}

/// Apply an incoming `HalEvent::Tuner` update to `KodoEngine`.
///
/// Ignores non-FM bands and `freq_khz == 0` (idle/unknown tuner sentinel) so a radio source
/// without a confirmed station never clamps the Kodo FM dial to 87.7 MHz or wipes RDS.
pub(super) fn apply_hal_tuner_event(engine: &mut KodoEngine, update: HalTunerUpdate<'_>) {
    if update.band != RadioBand::Fm || update.freq_khz == 0 {
        return;
    }
    let prev_freq = (engine.frame().audio.tuned_freq * 1000.0).round() as u32;
    if prev_freq != update.freq_khz {
        engine.set_tuned_freq_silent(update.freq_khz);
        engine.clear_live_rds();
    }
    if update.station.is_some() || update.radio_text.is_some() || update.pty.is_some() {
        engine.set_live_rds(
            update.freq_khz,
            update.station,
            update.pty,
            update.radio_text,
            update.stereo,
        );
    }
}

impl SupervisorCtx {
    /// Step 5c: Drain binary `/run/mzd/hal.sock` frames (`Hello`, `Event`, `Ack`), then clear
    /// stale ignition/warning state strictly AFTER pre-EOF frames if a disconnect edge occurred.
    pub(super) fn drain_and_dispatch_hal(
        &mut self,
        clock: FrameClock,
        snap: &StateSnapshot,
        hal_batch: &mut Vec<HalFrame>,
    ) {
        let disconnected_edge = self.hal.drain_hal(hal_batch);
        for frame in hal_batch.drain(..) {
            match frame {
                HalFrame::Hello(hello) => self.handle_hal_hello(*hello, clock),
                HalFrame::Event(ev) => self.handle_hal_event(ev, snap, clock),
                HalFrame::Ack { id, ack } => self.handle_hal_ack(id, &ack, snap, clock),
                HalFrame::Command { .. } => {}
            }
        }
        if disconnected_edge {
            self.bt.live_devices_authoritative = false;
            self.bt.pairing.reset_on_hal_disconnect();
            self.motion.ignition_observed = false;
            self.engine
                .handle_input(KodoInput::ClearVehicleWarnings, clock.elapsed_s);
        }
    }

    fn handle_hal_event(&mut self, ev: HalEvent, snap: &StateSnapshot, clock: FrameClock) {
        match ev {
            HalEvent::VolumeUi(ui) => self.handle_hal_volume_ui(ui, clock.elapsed_s),
            HalEvent::Audio {
                bose_amp,
                max_volume,
                eq,
                ..
            } => self.handle_hal_audio(bose_amp, max_volume, eq, clock),
            HalEvent::VehicleSetting { key_id, key, value } => {
                self.handle_hal_vehicle_setting(key_id, &key, &value, clock.elapsed_s);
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
            } => self.handle_hal_display(scrim_alpha, screen_off, snap, clock),
            HalEvent::Power {
                display_power_mode,
                ignition,
                battery_mv,
                ..
            } => self.handle_hal_power(display_power_mode, ignition, battery_mv, snap, clock),
            HalEvent::Bluetooth {
                adapter_name,
                discoverable,
                remaining_s,
                bt_ready,
                devices,
                fault,
                ..
            } => self.handle_hal_bluetooth(
                &adapter_name,
                discoverable,
                remaining_s,
                bt_ready,
                devices,
                fault.as_deref(),
                clock,
            ),
            HalEvent::Tuner {
                band,
                freq_khz,
                station,
                radio_text,
                pty,
                stereo,
                ..
            } => apply_hal_tuner_event(
                &mut self.engine,
                HalTunerUpdate {
                    band,
                    freq_khz,
                    station: station.as_deref(),
                    radio_text: radio_text.as_deref(),
                    pty: pty.as_deref(),
                    stereo,
                },
            ),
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
            HalEvent::BtDeviceBonded {
                mac,
                name,
                connected,
                repaired,
            } => self.handle_hal_bt_device_bonded(&mac, &name, connected, repaired, clock),
            HalEvent::BtPairingEnded { reason } => {
                self.bt
                    .pairing
                    .on_pairing_ended(reason, &mut self.subsys, &mut self.engine);
            }
            HalEvent::Vehicle {
                speed_kph_x10,
                gear,
                parking_brake,
                ..
            } => {
                self.handle_hal_vehicle_motion(speed_kph_x10, gear, parking_brake, clock.elapsed_s);
            }
            HalEvent::EnergyEconomy(ev) => self
                .engine
                .handle_input(KodoInput::EnergyEconomyUpdated(ev), clock.elapsed_s),
            HalEvent::Maintenance(ev) => {
                self.engine
                    .handle_input(KodoInput::MaintenanceUpdated(ev), clock.elapsed_s);
                self.sync_maint_cluster();
            }
            HalEvent::Powertrain(pt) => self.handle_hal_powertrain(pt, clock.elapsed_s),
            HalEvent::Lifecycle {
                storage: backing,
                can_uninstall,
                first_boot_notice,
                interlock_block,
                ..
            } => self.handle_hal_lifecycle(
                snap,
                backing,
                can_uninstall,
                first_boot_notice,
                interlock_block,
                clock.elapsed_s,
            ),
            HalEvent::UsbBundleReady(info) => self.handle_hal_usb_bundle(&info, clock.elapsed_s),
            HalEvent::GnssFix(obs) => {
                let action = self.subsys.on_gnss_fix(&obs, clock.now_ms);
                apply_gnss_maps_action(action, &mut self.map_rt, &mut self.engine, clock.elapsed_s);
            }
            HalEvent::TimeObservation(obs) => self.handle_hal_time_observation(obs, clock.now_ms),
            HalEvent::VehicleWarnings(ev) => self
                .engine
                .handle_input(KodoInput::VehicleWarningsUpdated(ev), clock.elapsed_s),
            HalEvent::SafetyAndAdas(ev) => self
                .engine
                .handle_input(KodoInput::SafetyAdasUpdated(ev), clock.elapsed_s),
            HalEvent::BodyLightingWipers(ev) => self
                .engine
                .handle_input(KodoInput::BodyLightingWipersUpdated(ev), clock.elapsed_s),
            // Variants consumed via `< 50 ns` `state.shm` seqlock or intentionally unused by Guest UI.
            HalEvent::Reverse { .. }
            | HalEvent::Camera { .. }
            | HalEvent::DoorUnlockWake
            | HalEvent::WatchdogHeartbeat { .. }
            | HalEvent::FlightRecorder { .. }
            | HalEvent::VehicleCapabilities(_)
            | HalEvent::KeylessAndDriver(_)
            | HalEvent::ParkingSensors(_)
            | HalEvent::VehicleDynamics(_)
            | HalEvent::HudStatus(_)
            | HalEvent::VehicleClock(_) => {}
        }
    }

    fn handle_hal_volume_ui(&mut self, ui: mzd_protocol::VolumeUiEvent, elapsed_s: f64) {
        if ui.max_level > 0 {
            self.display_cache.last_max_vol = ui.max_level;
        }
        self.display_cache.last_latched_mzd_stream = Some(ui.latched_stream);
        self.engine
            .handle_input(mzd_volume_ui_to_kodo_input(ui), elapsed_s);
        if matches!(ui.display_stream, MzdAudioStream::Nav) {
            self.subsys.on_nav_volume_ui(ui.level, ui.max_level);
        }
    }

    fn handle_hal_display(
        &mut self,
        scrim_alpha: u8,
        screen_off: bool,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) {
        if scrim_alpha != self.display_cache.last_scrim {
            self.display_cache.last_scrim = scrim_alpha;
            self.engine.handle_input(
                KodoInput::SetNightScrim(f32::from(self.display_cache.last_scrim) / 255.0),
                clock.elapsed_s,
            );
        }
        self.apply_screen_off_observation(screen_off, snap, clock);
    }

    fn handle_hal_vehicle_motion(
        &mut self,
        speed_kph_x10: u16,
        gear: mzd_protocol::VehicleGear,
        parking_brake: bool,
        elapsed_s: f64,
    ) {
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
                elapsed_s,
            );
            self.sync_maint_cluster();
        }
    }

    fn handle_hal_usb_bundle(&mut self, info: &mzd_protocol::UsbBundleInfo, elapsed_s: f64) {
        let ui = mzd_usb_bundle_to_kodo_ui(info);
        gl_log!(
            "MZD_USB_BUNDLE: present={} label='{}' can_install={}",
            info.present,
            info.display_label(),
            info.can_install
        );
        self.engine
            .handle_input(KodoInput::UsbOsBundleChanged(ui), elapsed_s);
    }

    fn handle_hal_time_observation(&mut self, obs: mzd_protocol::TimeObservation, now_ms: u64) {
        let fresh_snap = self.hal.read_state();
        let hal_mono_ms = fresh_snap.is_valid_header().then_some(fresh_snap.mono_ms);
        if self
            .clock_sync
            .on_hal_time_observation(obs, now_ms, hal_mono_ms)
        {
            self.clock_sync.sync_if_needed(now_ms);
        }
    }

    fn handle_hal_audio(
        &mut self,
        bose_amp: bool,
        max_volume: u8,
        eq: BTreeMap<AudioEqParam, i8>,
        clock: FrameClock,
    ) {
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

    fn handle_hal_vehicle_setting(
        &mut self,
        key_id: MzdVehicleSettingKey,
        key: &str,
        value: &mzd_protocol::VehicleSettingValue,
        elapsed_s: f64,
    ) {
        let resolved = if key_id != MzdVehicleSettingKey::Custom {
            key_id
        } else {
            MzdVehicleSettingKey::from_key_str(key)
        };
        if self.vehicle_echo_guard.apply_hal_vehicle_setting(
            &mut self.vehicle_state,
            resolved,
            value,
            Instant::now(),
        ) {
            self.engine.handle_input(
                KodoInput::VehicleCapabilitiesUpdated(self.vehicle_state),
                elapsed_s,
            );
        }
    }

    fn handle_hal_powertrain(&mut self, pt: mzd_protocol::PowertrainTelemetry, elapsed_s: f64) {
        let has_odo = pt.odometer_km.is_some();
        self.engine
            .handle_input(KodoInput::PowertrainUpdated(pt), elapsed_s);
        if has_odo {
            self.sync_maint_cluster();
        }
    }

    fn handle_hal_lifecycle(
        &mut self,
        snap: &StateSnapshot,
        backing: GuestStorageBacking,
        can_uninstall: bool,
        first_boot_notice: bool,
        interlock_block: InterlockBlock,
        elapsed_s: f64,
    ) {
        let mut ui = mzd_lifecycle_to_kodo_ui(
            snap,
            backing,
            can_uninstall,
            first_boot_notice,
            interlock_block,
        );
        if self.motion.last_speed_kph_x10 > ui.safety.speed_kph_x10 {
            ui.safety.speed_kph_x10 = self.motion.last_speed_kph_x10;
            ui.safety.parked = false;
        }
        self.engine
            .handle_input(KodoInput::SystemLifecycleUpdated(ui), elapsed_s);
    }

    fn handle_hal_power(
        &mut self,
        display_power_mode: mzd_protocol::DisplayPowerMode,
        ignition: IgnitionState,
        battery_mv: Option<u16>,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) {
        self.update_power_battery_and_ignition(battery_mv, ignition, clock.elapsed_s);
        let (wake_opt, clear_screen_off) = self.power_sync.on_power_event(display_power_mode, snap);
        self.apply_power_transition(wake_opt, clear_screen_off, snap, clock);
    }

    fn update_power_battery_and_ignition(
        &mut self,
        battery_mv: Option<u16>,
        ignition: IgnitionState,
        elapsed_s: f64,
    ) {
        if battery_mv.is_some() && battery_mv != self.display_cache.last_battery_mv {
            self.display_cache.last_battery_mv = battery_mv;
            self.engine.handle_input(
                KodoInput::BatteryVoltageUpdated(self.display_cache.last_battery_mv),
                elapsed_s,
            );
        }
        if !self.motion.ignition_observed || ignition != self.motion.last_ignition {
            self.motion.ignition_observed = true;
            self.motion.last_ignition = ignition;
            self.engine
                .handle_input(KodoInput::IgnitionStateChanged(ignition), elapsed_s);
            self.sync_maint_cluster();
        }
    }

    fn apply_power_transition(
        &mut self,
        wake_opt: Option<bool>,
        clear_screen_off: bool,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) {
        self.subsys
            .set_audio_output_ready(self.power_sync.is_power_awake());
        if let Some(awake) = wake_opt {
            self.apply_wake_sleep_now(awake, snap, clock);
        }
        if clear_screen_off {
            let _ = self.hal.send_hal(HalCommand::SetScreenOff { off: false });
        }
    }

    fn handle_hal_bluetooth(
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

    fn handle_hal_bt_device_bonded(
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
