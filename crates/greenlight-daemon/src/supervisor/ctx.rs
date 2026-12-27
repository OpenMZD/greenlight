// SPDX-License-Identifier: GPL-3.0-or-later
//! Cohesive [`SupervisorCtx`] runtime state container and shared cross-module accessors.

use super::boot_waterfall::{BootWaterfall, flush_guest_storage_barrier};
use super::bt_pairing::{BootBtCacheState, BtPairingSync};
use super::camera_video::{CameraVideoState, EdgeLumaState};
use super::carplay_video::CarPlayVideoState;
use super::display_backend::{DisplayBackend, DrmYieldTracker};
use super::drm_flip::DemandFlipState;
use super::frame_telemetry::FrameTelemetryState;
use super::power::{BacklightScaleSync, DisplayPowerSync};
use super::settings_maint::{MaintSyncState, VehicleMotionGate};
use super::vehicle_echo::{PendingHalAckTracker, VehicleStateEchoGuard};
use crate::carplay_hid::{CarPlayHidSender, CarPlayHidState};
use crate::clock_sync::{ClockSyncController, RuntimeClockSink};
use crate::guest_storage::{AsyncGuestStorageFlusher, GuestStorage};
use crate::input::UiEvent;
use crate::kodo_host::PacedDmabufClient;
use crate::maps::MapRuntime;
use crate::media::UsbAudioPlayer;
use crate::mzd_adapter::MzdGuestClient;
use crate::subsystems::GuestSubsystems;
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use greenlight_carplay::{ContinuityEvent, OemIconSet};
use greenlight_compositor::projection_shm;
use greenlight_compositor::ui::HardwareStatus;
use greenlight_daemon::multitouch::{MultiTouchRouter, TouchTimestampClock};
use greenlight_daemon::realtime_input::RealtimeInputBridge;
use greenlight_kodo::state::{KodoAction, KodoEngine, KodoVehicleState};
use greenlight_recorder::FlightEmitter;
use mzd_protocol::{
    AudioStream as MzdAudioStream, BluetoothDevice, HalFrame, IgnitionState, MzdInputEvent,
    VehicleGear,
};
use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub(super) struct BootRuntimeState {
    pub(super) boot_t: Instant,
    pub(super) reveal_started_at: Instant,
    pub(super) deferred_boot_started: bool,
    pub(super) acc_on_reveal_emitted: bool,
    pub(super) drive_recorded_this_boot: bool,
    pub(super) exit_on_shutdown: bool,
}

#[derive(Default)]
pub(super) struct HalRuntimeState {
    pub(super) ack_tracker: PendingHalAckTracker,
    pub(super) was_mzd_connected: bool,
    pub(super) pending_usb_update_cmd_id: Option<u32>,
    pub(super) pending_boot_menu_cmd_id: Option<u32>,
    pub(super) pending_reboot_stock_cmd_id: Option<u32>,
    pub(super) last_warnings_log_sig: (u64, bool),
}

pub(super) struct VehicleMotionCache {
    pub(super) rev_hw: bool,
    pub(super) rev_override: bool,
    pub(super) last_steer_x10: i16,
    pub(super) last_speed_kph_x10: u16,
    pub(super) last_vehicle_gear: VehicleGear,
    pub(super) last_parking_brake: bool,
    pub(super) last_ignition: IgnitionState,
    pub(super) ignition_observed: bool,
}

pub(super) struct VehicleDisplayCache {
    pub(super) last_night: bool,
    pub(super) last_scrim: u8,
    pub(super) last_live_usb_try: bool,
    pub(super) last_hud_hold: bool,
    pub(super) last_max_vol: u8,
    pub(super) last_latched_mzd_stream: Option<MzdAudioStream>,
    pub(super) last_battery_mv: Option<u16>,
    pub(super) last_utc_day: Option<u32>,
}

pub(super) struct BtRuntimeState {
    pub(super) devices: Vec<BluetoothDevice>,
    pub(super) boot_cache: BootBtCacheState,
    pub(super) pairing: BtPairingSync,
    pub(super) pending_ssp_addr: Option<String>,
    pub(super) active_connect_mac: Option<String>,
    pub(super) last_active_carplay_mac: Option<String>,
}

pub(super) struct InputRuntimeState {
    pub(super) hid_sender: Arc<CarPlayHidSender>,
    pub(super) carplay_hid: CarPlayHidState,
    pub(super) multitouch: MultiTouchRouter,
    pub(super) touch_clock: TouchTimestampClock,
    pub(super) input_bridge: Option<RealtimeInputBridge>,
    pub(super) native_touch_down: bool,
    pub(super) udp_events: Arc<Mutex<VecDeque<UiEvent>>>,
    pub(super) input_batch: Vec<MzdInputEvent>,
    pub(super) udp_batch: Vec<UiEvent>,
}

impl InputRuntimeState {
    pub(super) fn new() -> Self {
        Self {
            hid_sender: Arc::new(CarPlayHidSender::open()),
            carplay_hid: CarPlayHidState::default(),
            multitouch: MultiTouchRouter::new(),
            touch_clock: TouchTimestampClock::new(),
            input_bridge: None,
            native_touch_down: false,
            udp_events: Arc::new(Mutex::new(VecDeque::new())),
            input_batch: Vec::with_capacity(64),
            udp_batch: Vec::with_capacity(16),
        }
    }
}

#[derive(Default)]
pub(super) struct UsbAudioRuntimeState {
    pub(super) player: Option<UsbAudioPlayer>,
    pub(super) last_usb_lib_gen: u64,
    pub(super) last_usb_gen: u64,
    pub(super) last_usb_rms_bits: Option<u32>,
}

pub(super) struct ScratchBuffers {
    pub(super) proj_buf: Vec<u32>,
    pub(super) cam_buf: Vec<u32>,
    pub(super) hal_batch: Vec<HalFrame>,
    pub(super) cont_batch: Vec<ContinuityEvent>,
    pub(super) kodo_actions: Vec<KodoAction>,
}

impl ScratchBuffers {
    pub(super) fn new() -> Self {
        Self {
            proj_buf: Vec::new(),
            cam_buf: Vec::new(),
            hal_batch: Vec::with_capacity(32),
            cont_batch: Vec::with_capacity(16),
            kodo_actions: Vec::with_capacity(16),
        }
    }
}

/// Complete runtime context owned by the 60 Hz Layer-2 CMU compositor supervisor.
pub(super) struct SupervisorCtx {
    pub(super) ui_rec: FlightEmitter,
    pub(super) waterfall: BootWaterfall,
    pub(super) mzd: MzdGuestClient,
    pub(super) storage: GuestStorage,
    pub(super) async_storage: Option<AsyncGuestStorageFlusher>,
    pub(super) engine: KodoEngine,
    pub(super) subsys: GuestSubsystems,
    pub(super) backend: Option<DisplayBackend>,
    pub(super) backend_is_gles: bool,
    pub(super) hw_status: Arc<Mutex<HardwareStatus>>,
    pub(super) oem_icons_rx: Option<mpsc::Receiver<Option<OemIconSet>>>,
    pub(super) video_ipc: Option<PacedDmabufClient>,
    pub(super) camera_ipc: Option<PacedDmabufClient>,
    pub(super) proj_reader: Option<projection_shm::linux::ProjectionShmReader>,
    pub(super) cam_reader: Option<projection_shm::linux::ProjectionShmReader>,
    pub(super) continuity_bridge: Option<ContinuityIpcBridge>,
    pub(super) map_rt: Option<MapRuntime>,
    pub(super) clock_sync: ClockSyncController<RuntimeClockSink>,
    pub(super) power_sync: DisplayPowerSync,
    pub(super) backlight_scale: BacklightScaleSync,
    pub(super) drm_yield: DrmYieldTracker,
    pub(super) demand_flip: DemandFlipState,
    pub(super) telemetry: FrameTelemetryState,
    pub(super) vehicle_state: KodoVehicleState,
    pub(super) vehicle_echo_guard: VehicleStateEchoGuard,
    pub(super) maint_sync: MaintSyncState,
    pub(super) boot: BootRuntimeState,
    pub(super) hal: HalRuntimeState,
    pub(super) motion: VehicleMotionCache,
    pub(super) display_cache: VehicleDisplayCache,
    pub(super) bt: BtRuntimeState,
    pub(super) input: InputRuntimeState,
    pub(super) usb_audio: UsbAudioRuntimeState,
    pub(super) cp_video: CarPlayVideoState,
    pub(super) cam_video: CameraVideoState,
    pub(super) edge_luma: EdgeLumaState,
    pub(super) scratch: ScratchBuffers,
    pub(super) prev_set_scroll_sample: (f32, f32, f32),
    pub(super) last_1hz_sec: u64,
}

impl SupervisorCtx {
    pub(super) fn motion_gate(&self) -> VehicleMotionGate {
        VehicleMotionGate {
            rev_hw: self.motion.rev_hw,
            ignition: self.motion.last_ignition,
            speed_kph_x10: self.motion.last_speed_kph_x10,
            gear: self.motion.last_vehicle_gear,
        }
    }

    pub(super) fn shutdown_cleanup(&mut self) {
        self.settle_in_flight_blocking();
        if let Err(e) = flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage) {
            gl_warn!("MZD_GUEST_STORAGE_EXIT_FLUSH_ERR: {e}");
        }
    }
}
