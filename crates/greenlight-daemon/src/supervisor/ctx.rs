// SPDX-License-Identifier: GPL-3.0-or-later
//! Cohesive [`SupervisorCtx`] runtime state container built from owning sub-controllers
//! (`HalBridge`, `VideoPresentationPipeline`, `InputPipeline`).

use super::FrameClock;
use super::boot_waterfall::{BootWaterfall, flush_guest_storage_barrier};
use super::bt_pairing::BtPairingSync;
use super::camera::CameraControls;
use super::dev_sync::{
    ApplyStagedUpdateRequest, DevSyncAction, DevSyncController, DevSyncOutputs, DevSyncVehicleCtx,
    StorageTarget, VehicleInterlock,
};
use super::hal_bridge::HalBridge;
use super::input_dispatch::InputPipeline;
use super::power::{BacklightScaleSync, DisplayPowerSync, send_shutdown_carplay_disconnect};
use super::settings_maint::{MaintSyncState, VehicleMotionGate};
use super::vehicle_echo::VehicleStateEchoGuard;
use super::video::{VideoExternalRefs, VideoPresentationPipeline};
use crate::clock_sync::{ClockSyncController, RuntimeClockSink};
use crate::guest_storage::{AsyncGuestStorageFlusher, GuestStorage};
use crate::maps::MapRuntime;
use crate::media::UsbAudioPlayer;
use crate::subsystems::GuestSubsystems;
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use greenlight_carplay::OemIconSet;
use greenlight_kodo::state::{KodoEngine, KodoVehicleState};
use greenlight_recorder::FlightEmitter;
use greenlight_sync::ApplyStagedUpdateError;
use mzd_protocol::{
    AudioStream as MzdAudioStream, BluetoothDevice, IgnitionState, PowerPhase, VehicleGear,
};
use std::sync::mpsc;
use std::time::Instant;

pub(super) struct BootRuntimeState {
    pub(super) boot_t: Instant,
    pub(super) reveal_started_at: Instant,
    pub(super) deferred_boot_started: bool,
    pub(super) acc_on_reveal_emitted: bool,
    pub(super) drive_recorded_this_boot: bool,
    pub(super) exit_on_shutdown: bool,
}

pub(super) struct VehicleMotionCache {
    pub(super) rev_override: bool,
    pub(super) last_rev_override: bool,
    pub(super) last_steer_x10: i16,
    pub(super) last_speed_kph_x10: u16,
    pub(super) last_vehicle_gear: VehicleGear,
    pub(super) last_parking_brake: bool,
    pub(super) last_ignition: IgnitionState,
    pub(super) ignition_observed: bool,
    pub(super) last_power_phase: PowerPhase,
}

pub(super) struct VehicleDisplayCache {
    pub(super) last_night: bool,
    pub(super) last_scrim: u8,
    pub(super) last_live_usb_try: bool,
    pub(super) last_hud_hold: bool,
    pub(super) last_max_vol: u8,
    pub(super) last_latched_mzd_stream: Option<MzdAudioStream>,
    pub(super) last_hal_audio_output_ready: Option<bool>,
    pub(super) last_battery_mv: Option<u16>,
    pub(super) last_utc_day: Option<u32>,
}

pub(super) struct BtRuntimeState {
    pub(super) devices: Vec<BluetoothDevice>,
    pub(super) hydrating_from_cache: bool,
    pub(super) live_devices_authoritative: bool,
    pub(super) pairing: BtPairingSync,
    pub(super) pending_ssp_addr: Option<String>,
    pub(super) active_connect_mac: Option<String>,
    pub(super) last_active_carplay_mac: Option<String>,
}

#[derive(Default)]
pub(super) struct UsbAudioRuntimeState {
    pub(super) player: Option<UsbAudioPlayer>,
    pub(super) last_usb_lib_gen: u64,
    pub(super) last_usb_gen: u64,
    pub(super) last_usb_rms_bits: Option<u32>,
}

/// Complete runtime context owned by the 60 Hz Layer-2 CMU compositor supervisor.
pub(super) struct SupervisorCtx {
    pub(super) ui_rec: FlightEmitter,
    pub(super) waterfall: BootWaterfall,
    pub(super) hal: HalBridge,
    pub(super) video: VideoPresentationPipeline,
    pub(super) input: InputPipeline,
    pub(super) storage: GuestStorage,
    pub(super) async_storage: Option<AsyncGuestStorageFlusher>,
    pub(super) camera_controls: CameraControls,
    pub(super) engine: KodoEngine,
    pub(super) subsys: GuestSubsystems,
    pub(super) oem_icons_rx: Option<mpsc::Receiver<Option<OemIconSet>>>,
    pub(super) continuity_bridge: Option<ContinuityIpcBridge>,
    pub(super) map_rt: Option<MapRuntime>,
    pub(super) clock_sync: ClockSyncController<RuntimeClockSink>,
    pub(super) power_sync: DisplayPowerSync,
    pub(super) backlight_scale: BacklightScaleSync,
    pub(super) vehicle_state: KodoVehicleState,
    pub(super) vehicle_echo_guard: VehicleStateEchoGuard,
    pub(super) maint_sync: MaintSyncState,
    pub(super) boot: BootRuntimeState,
    pub(super) motion: VehicleMotionCache,
    pub(super) display_cache: VehicleDisplayCache,
    pub(super) bt: BtRuntimeState,
    pub(super) fm_opt_in: bool,
    pub(super) native_fm: super::fm::NativeFm,
    pub(super) usb_audio: UsbAudioRuntimeState,
    pub(super) dev_sync: DevSyncController,
    pub(super) last_1hz_sec: u64,
}

impl SupervisorCtx {
    /// Single authoritative hardware Reverse state inside `greenlight` (`KodoEngine`).
    #[inline]
    pub(super) fn is_reverse_engaged(&self) -> bool {
        self.engine.hw_reverse_engaged()
    }

    pub(super) fn motion_gate(&self) -> VehicleMotionGate {
        VehicleMotionGate {
            rev_hw: self.is_reverse_engaged(),
            ignition: self.motion.last_ignition,
            speed_kph_x10: self.motion.last_speed_kph_x10,
            gear: self.motion.last_vehicle_gear,
        }
    }

    pub(super) fn teardown_local_carplay_video(&mut self, elapsed_s: f64) {
        self.video.teardown_carplay_video(
            &mut self.engine,
            self.hal.run_dir(),
            &self.waterfall,
            &self.ui_rec,
            elapsed_s,
        );
    }

    pub(super) fn dev_sync_vehicle_ctx(&self) -> DevSyncVehicleCtx {
        let interlock = if self.is_reverse_engaged() {
            VehicleInterlock::Reverse
        } else if self.engine.system_lifecycle().is_moving_or_unparked()
            || self.motion.last_speed_kph_x10 > 0
            || matches!(
                self.motion.last_vehicle_gear,
                VehicleGear::Drive | VehicleGear::Low | VehicleGear::Reverse
            )
        {
            VehicleInterlock::Unparked
        } else {
            VehicleInterlock::Parked
        };
        let storage = if self.display_cache.last_live_usb_try {
            StorageTarget::LiveUsbTry
        } else {
            StorageTarget::Installed
        };
        DevSyncVehicleCtx {
            interlock,
            awake: self.power_sync.is_power_awake(),
            storage,
            hal_connected: self.hal.is_connected(),
            power_phase: self.motion.last_power_phase,
        }
    }

    pub(super) fn poll_dev_sync(&mut self, clock: FrameClock) {
        let vctx = self.dev_sync_vehicle_ctx();
        let out = self.dev_sync.poll(vctx, clock.now);
        self.apply_dev_sync_outputs(out, clock);
    }

    pub(super) fn dispatch_dev_sync_action(&mut self, act: DevSyncAction, clock: FrameClock) {
        let vctx = self.dev_sync_vehicle_ctx();
        let out = self.dev_sync.handle_action(act, vctx, clock.now);
        self.apply_dev_sync_outputs(out, clock);
    }

    pub(super) fn apply_dev_sync_outputs(&mut self, out: DevSyncOutputs, clock: FrameClock) {
        if out.disconnect_carplay {
            let disc =
                send_shutdown_carplay_disconnect(self.continuity_bridge.as_mut(), clock.now_ms);
            self.subsys
                .on_shutdown_carplay_disconnect_sent(disc.sent_disconnect);
            if disc.unix_dropped {
                self.subsys.on_continuity_disconnected(
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
            }
        }
        for ki in out.kodo_inputs {
            self.engine.handle_input(ki, clock.elapsed_s);
        }
        for cmd in out.hal_cmds {
            let _ = self.hal.send_hal(cmd);
        }
        if let Some(req) = out.apply_staged_update {
            self.handle_apply_staged_update_request(req);
        }
    }

    fn handle_apply_staged_update_request(&mut self, req: ApplyStagedUpdateRequest) {
        let vctx = self.dev_sync_vehicle_ctx();
        if vctx.is_live_usb() {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "System updates cannot be installed in Live-USB Try mode.".to_string(),
            )));
            return;
        }
        if !vctx.is_parked_awake() {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "Shift to Park to install a system update.".to_string(),
            )));
            return;
        }
        if !vctx.hal_connected {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "Mazda HAL is offline; cannot trigger system update.".to_string(),
            )));
            return;
        }
        if let Err(e) = flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage) {
            gl_warn!("DEV_SYNC_APPLY_STAGED_STORAGE_FLUSH_ERR: {e}");
            req.resolve(Err(ApplyStagedUpdateError::Internal(format!(
                "Failed flushing car settings before update: {e}"
            ))));
            return;
        }
        match self.hal.request_apply_staged_update(None, req) {
            Ok(id) => gl_log!("DEV_SYNC_APPLY_STAGED_DISPATCHED: id={id}"),
            Err(notice) => {
                gl_warn!("DEV_SYNC_APPLY_STAGED_UNAVAILABLE: {notice}");
                if !self.is_reverse_engaged() {
                    self.engine.set_status_notice_for(notice, 4.0);
                }
            }
        }
    }

    pub(super) fn shutdown_cleanup(&mut self) {
        self.dev_sync.shutdown_all();
        let ext = VideoExternalRefs {
            engine: &self.engine,
            run_dir: self.hal.run_dir(),
            waterfall: &self.waterfall,
            ui_rec: &self.ui_rec,
        };
        self.video.settle_in_flight_blocking(ext);
        if let Err(e) = flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage) {
            gl_warn!("MZD_GUEST_STORAGE_EXIT_FLUSH_ERR: {e}");
        }
    }
}
