// SPDX-License-Identifier: GPL-3.0-or-later
//! Cold-boot [`SupervisorCtx`] initialization (Layer-1 connect, DRM/KMS open, backlight reveal)
//! and deferred post-reveal startup of background subsystems.

use super::boot_waterfall::{
    BootWaterfall, ColdBootEngineConfig, classify_boot_reveal_mode, prepare_cold_boot_engine,
    should_start_deferred_boot_subsystems_for_frame,
};
use super::bt_pairing::{BootBtCacheState, BtPairingSync, cached_paired_devices_to_bt};
use super::camera_video::{CameraVideoState, EdgeLumaState};
use super::carplay_video::CarPlayVideoState;
use super::ctx::{
    BootRuntimeState, BtRuntimeState, HalRuntimeState, InputRuntimeState, ScratchBuffers,
    SupervisorCtx, UsbAudioRuntimeState, VehicleDisplayCache, VehicleMotionCache,
};
use super::display_backend::{DisplayBackend, DrmYieldTracker};
use super::drm_flip::DemandFlipState;
use super::frame_telemetry::FrameTelemetryState;
use super::power::{BacklightScaleSync, ColdBootBacklightConfig, DisplayPowerSync};
use super::settings_maint::{
    MaintSyncState, hydrate_kodo_and_subsys_from_settings, push_display_prefs_to_mzdd,
};
use super::vehicle_echo::{
    PendingHalAckTracker, VehicleStateEchoGuard, send_hal_cmd_tracked, signal_guest_ready_tracked,
};
use super::{env_flag_enabled, resolve_camera_shm_path};
use crate::clock_sync::ClockSyncController;
use crate::guest_storage::{AsyncGuestStorageFlusher, GuestStorage};
use crate::input;
use crate::kodo_host::PacedDmabufClient;
use crate::log_ts::mono_now_ms;
use crate::maps::MapRuntime;
use crate::media::UsbAudioPlayer;
use crate::mzd_adapter::{MzdGuestClient, mzd_stream_to_kodo, mzd_vol_to_kodo};
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use crate::subsystems::{
    GuestSubsystems, button_router_config_from_env, lazy_take_screen_config_from_env,
    try_load_oem_icons_in,
};
use greenlight_compositor::projection_shm;
use greenlight_compositor::ui::HardwareStatus;
use greenlight_daemon::profiler::BootStage;
use greenlight_daemon::realtime_input::RealtimeInputBridge;
use greenlight_kodo::state::{KodoEngine, KodoInput, KodoVehicleState};
use greenlight_recorder::FlightEmitter;
use mzd_dmabuf_egl::{resolve_camera_sock_path, resolve_video_sock_path};
use mzd_protocol::{
    AudioStream as MzdAudioStream, IgnitionState, MzdFlags, StateSnapshot, VehicleGear,
};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct ColdDisplayReady {
    backend: DisplayBackend,
    backend_is_gles: bool,
    backend_tag: &'static str,
    camera_shm_path: std::path::PathBuf,
    camera_ipc: Option<PacedDmabufClient>,
    cam_reader: Option<projection_shm::linux::ProjectionShmReader>,
    hal_ack_tracker: PendingHalAckTracker,
    backlight_scale: BacklightScaleSync,
    stealth_prewake_boot: bool,
}

impl SupervisorCtx {
    pub(super) fn init(exit_on_shutdown: bool) -> Self {
        let profile_stutters = env_flag_enabled("GREENLIGHT_PROFILE_STUTTERS");
        let boot_t = Instant::now();
        let ui_rec = FlightEmitter::new("daemon");
        let waterfall = BootWaterfall::new(FlightEmitter::new("daemon"));
        waterfall.emit_stage(BootStage::GreenlightdReady, Some("exec_mzd_guest"));

        let mut mzd = MzdGuestClient::new_default();
        if !mzd.connect_with_wait(Duration::from_millis(1_500)) {
            gl_warn!(
                "MZD_INITIAL_CONNECT_TIMEOUT: run_dir={} — continuing with 150 ms reconnect",
                mzd.run_dir().display()
            );
        }
        if mzd.claim_drm_master_if_failover(Duration::from_millis(250)) {
            gl_log!("MZD_DRM_FAILOVER_CLAIMED_BY_GUEST");
        }
        let init_snap = mzd.read_state();
        let storage = GuestStorage::open_from_env();
        gl_log!(
            "GREENLIGHT_GUEST_INIT: run_dir={} storage_dir={} mzd_connected={}",
            mzd.run_dir().display(),
            storage.dir().display(),
            mzd.is_connected()
        );

        let (mut engine, mut subsys, power_sync, init_display) =
            init_engine_from_snapshot(&init_snap, &storage);
        let init_rev = init_snap.is_reverse();
        let init_cam_locked = init_snap.camera_sig_state == 2;
        let init_cam_warming = !init_cam_locked;
        let paint_home_frame1 = prepare_cold_boot_engine(
            &mut engine,
            ColdBootEngineConfig {
                init_rev,
                init_cam_locked,
                init_cam_warming,
                initial_should_sleep: power_sync.initial_should_sleep(),
            },
        );
        subsys.sync_reverse_state(init_rev, mono_now_ms(), &mut engine, 0.0);

        let disp = open_display_and_announce_ready(
            &mut mzd,
            &storage,
            &mut engine,
            &waterfall,
            &init_snap,
            &power_sync,
            paint_home_frame1,
            boot_t,
        );

        let bt_devices = cached_paired_devices_to_bt(&storage.settings().cached_paired_devices);
        let boot_bt_cache =
            BootBtCacheState::new(!storage.settings().cached_paired_devices.is_empty());
        let demand_flip = DemandFlipState::new(engine.frame().night_scrim_alpha);
        let clock_sync = ClockSyncController::for_runtime(mzd.run_dir());
        let was_mzd_connected = mzd.is_connected();

        gl_log!("=== GREENLIGHT_CMU_SUPERVISOR_RUNNING ===");

        Self {
            ui_rec,
            waterfall,
            mzd,
            storage,
            async_storage: None,
            engine,
            subsys,
            backend: Some(disp.backend),
            backend_is_gles: disp.backend_is_gles,
            hw_status: Arc::new(Mutex::new(HardwareStatus::default())),
            oem_icons_rx: None,
            video_ipc: None,
            camera_ipc: disp.camera_ipc,
            proj_reader: None,
            cam_reader: disp.cam_reader,
            continuity_bridge: None,
            map_rt: None,
            clock_sync,
            power_sync,
            backlight_scale: disp.backlight_scale,
            drm_yield: DrmYieldTracker::default(),
            demand_flip,
            telemetry: FrameTelemetryState::new(profile_stutters, disp.backend_tag, boot_t),
            vehicle_state: KodoVehicleState::default(),
            vehicle_echo_guard: VehicleStateEchoGuard::default(),
            maint_sync: MaintSyncState::default(),
            boot: BootRuntimeState {
                boot_t,
                reveal_started_at: Instant::now(),
                deferred_boot_started: false,
                acc_on_reveal_emitted: !disp.stealth_prewake_boot,
                drive_recorded_this_boot: false,
                exit_on_shutdown,
            },
            hal: HalRuntimeState {
                ack_tracker: disp.hal_ack_tracker,
                was_mzd_connected,
                ..HalRuntimeState::default()
            },
            motion: VehicleMotionCache {
                rev_hw: init_rev,
                rev_override: false,
                last_steer_x10: init_snap.steering_deg_x10,
                last_speed_kph_x10: init_snap.speed_kph_x10,
                last_vehicle_gear: VehicleGear::Unknown,
                last_parking_brake: false,
                last_ignition: IgnitionState::Run,
                ignition_observed: false,
            },
            display_cache: init_display,
            bt: BtRuntimeState {
                devices: bt_devices,
                boot_cache: boot_bt_cache,
                pairing: BtPairingSync::default(),
                pending_ssp_addr: None,
                active_connect_mac: None,
                last_active_carplay_mac: None,
            },
            input: InputRuntimeState::new(),
            usb_audio: UsbAudioRuntimeState::default(),
            cp_video: CarPlayVideoState::default(),
            cam_video: CameraVideoState {
                shm_path: disp.camera_shm_path,
                last_shm_retry: None,
                last_cam_seq: 0,
                cam_has_frame: false,
                last_cam_ipc_sig: None,
                last_cam_signal: init_rev.then_some((init_cam_locked, init_cam_warming)),
                last_reverse_edge_luma: None,
            },
            edge_luma: EdgeLumaState::default(),
            scratch: ScratchBuffers::new(),
            prev_set_scroll_sample: (0.0, 0.0, 0.0),
            last_1hz_sec: 0,
        }
    }

    /// Step 5a-0: One-shot post-reveal startup of deferred background subsystems strictly after
    /// the cold-boot First Breath reveal settles.
    pub(super) fn maybe_start_deferred_boot_subsystems(&mut self) {
        if self.boot.deferred_boot_started
            || !should_start_deferred_boot_subsystems_for_frame(
                self.engine.frame(),
                self.motion.rev_hw,
                self.boot.reveal_started_at.elapsed(),
            )
        {
            return;
        }
        self.boot.deferred_boot_started = true;
        push_display_prefs_to_mzdd(
            self.storage.settings(),
            &mut self.mzd,
            &mut self.hal.ack_tracker,
        );

        let (oem_tx, oem_rx) = mpsc::sync_channel(1);
        let oem_run_dir = self.mzd.run_dir().to_path_buf();
        self.oem_icons_rx =
            match thread::Builder::new()
                .name("gl-oem-icons".into())
                .spawn(move || {
                    #[cfg(target_os = "linux")]
                    unsafe {
                        let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 5);
                    }
                    let _ = oem_tx.send(try_load_oem_icons_in(&oem_run_dir));
                }) {
                Ok(_) => Some(oem_rx),
                Err(e) => {
                    gl_warn!("CARPLAY_OEM_ICONS_THREAD_ERR: {e} (loading inline)");
                    self.subsys
                        .set_oem_icons(try_load_oem_icons_in(self.mzd.run_dir()));
                    None
                }
            };
        self.async_storage = Some(AsyncGuestStorageFlusher::spawn());

        self.video_ipc = Some(PacedDmabufClient::new(resolve_video_sock_path()));
        if self.camera_ipc.is_none() && self.backend_is_gles {
            self.camera_ipc = Some(PacedDmabufClient::new(resolve_camera_sock_path()));
        }
        self.proj_reader = std::env::var_os("MZD_PROJECTION_SHM")
            .filter(|v| !v.is_empty())
            .and_then(|p| {
                projection_shm::linux::ProjectionShmReader::open_readonly(p.as_ref()).ok()
            });
        if self.cam_reader.is_none() {
            self.cam_reader =
                projection_shm::linux::ProjectionShmReader::open_readonly(&self.cam_video.shm_path)
                    .ok();
        }

        let cb = ContinuityIpcBridge::connect_default();
        if cb.is_connected() {
            self.subsys.on_continuity_connected();
        }
        self.continuity_bridge = Some(cb);

        let mut rt = MapRuntime::spawn_native();
        rt.set_reverse_engaged(self.motion.rev_hw);
        self.map_rt = Some(rt);
        self.usb_audio.player = Some(UsbAudioPlayer::new());
        input::spawn_control_udp_thread(Arc::clone(&self.input.udp_events));

        let taken_input = self.mzd.take_input_client();
        match RealtimeInputBridge::spawn(
            self.mzd.run_dir().to_path_buf(),
            taken_input,
            Arc::clone(&self.input.hid_sender),
            false,
        ) {
            Ok(bridge) => self.input.input_bridge = Some(bridge),
            Err((e, returned_input)) => {
                gl_warn!("GREENLIGHT_RT_INPUT_SPAWN_ERR: {e} (falling back to 60Hz input drain)");
                self.mzd.restore_input_client(returned_input);
            }
        }

        #[cfg(target_os = "linux")]
        if let Err(e) = thread::Builder::new().name("gl-usb-scan".into()).spawn(|| {
            unsafe {
                let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 5);
            }
            loop {
                let _ = crate::media::refresh_usb_music_cache();
                thread::sleep(Duration::from_secs(2));
            }
        }) {
            gl_warn!("GREENLIGHT_USB_SCAN_THREAD_ERR: {e}");
        }

        gl_log!(
            "GREENLIGHT_POST_REVEAL_SUBSYSTEMS_READY: wake={:.3} rev_hw={} elapsed_ms={}",
            self.engine.frame().wake,
            self.motion.rev_hw,
            self.boot.reveal_started_at.elapsed().as_millis()
        );
    }
}

fn open_display_and_announce_ready(
    mzd: &mut MzdGuestClient,
    storage: &GuestStorage,
    engine: &mut KodoEngine,
    waterfall: &BootWaterfall,
    init_snap: &StateSnapshot,
    power_sync: &DisplayPowerSync,
    paint_home_frame1: bool,
    boot_t: Instant,
) -> ColdDisplayReady {
    let init_rev = init_snap.is_reverse();
    let backend = DisplayBackend::open(engine, init_rev, paint_home_frame1);
    let backend_is_gles = backend.is_kodo_gles();
    let backend_tag = if backend_is_gles {
        "kodo_gles2"
    } else {
        "cpu_drm"
    };
    let frame_detail = format!(
        "backend={backend_tag},exec_ms={}",
        boot_t.elapsed().as_millis()
    );
    waterfall.emit_stage(BootStage::DrmReady, Some(&frame_detail));
    waterfall.emit_custom("kodo_first_frame", Some(&frame_detail));

    let camera_shm_path = resolve_camera_shm_path();
    let camera_ipc =
        (init_rev && backend_is_gles).then(|| PacedDmabufClient::new(resolve_camera_sock_path()));
    let cam_reader = init_rev
        .then(|| projection_shm::linux::ProjectionShmReader::open_readonly(&camera_shm_path).ok())
        .flatten();

    let mut hal_ack_tracker = PendingHalAckTracker::default();
    let stealth_prewake_boot = power_sync.initial_should_sleep() && !init_rev;
    let mut backlight_scale = BacklightScaleSync::new();
    if let Some(cmd) = backlight_scale.initial_cold_boot_cmd(ColdBootBacklightConfig {
        boot_veil_active: engine.is_boot_veil_active(),
        init_rev,
        stealth_prewake_boot,
        night_mode: init_snap.is_night_mode(),
    }) {
        let _ = send_hal_cmd_tracked(mzd, &mut hal_ack_tracker, cmd);
    }

    let init_caps = backend.guest_ready_caps();
    if !signal_guest_ready_tracked(mzd, &mut hal_ack_tracker, init_caps) {
        gl_warn!("MZD_GUEST_READY_INIT_SEND_ERR: caps=0x{init_caps:x}");
    }
    let reveal_bl = mzd
        .read_state()
        .backlight_pct
        .max(storage.settings().day_brightness_pct);
    if stealth_prewake_boot {
        waterfall.emit_custom("stealth_prewake_ready", Some(&frame_detail));
    } else {
        waterfall.emit_custom(
            "backlight_revealed",
            Some(&format!("brightness_pct={reveal_bl}")),
        );
        let reveal_mode = classify_boot_reveal_mode(engine.frame(), init_rev);
        gl_log!(
            "GREENLIGHT_BOOT_REVEAL: mode={} paired={} cp_live={} dmabuf=false",
            reveal_mode.as_str(),
            engine.paired_devices().len(),
            engine.frame().carplay_live,
        );
    }
    if engine.is_cold_boot_reveal_armed() && !power_sync.initial_should_sleep() {
        engine.begin_cold_boot_reveal();
    }

    ColdDisplayReady {
        backend,
        backend_is_gles,
        backend_tag,
        camera_shm_path,
        camera_ipc,
        cam_reader,
        hal_ack_tracker,
        backlight_scale,
        stealth_prewake_boot,
    }
}

fn init_engine_from_snapshot(
    init_snap: &StateSnapshot,
    storage: &GuestStorage,
) -> (
    KodoEngine,
    GuestSubsystems,
    DisplayPowerSync,
    VehicleDisplayCache,
) {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new_with_lazy_take(
        button_router_config_from_env(),
        None,
        lazy_take_screen_config_from_env(),
    );
    hydrate_kodo_and_subsys_from_settings(storage.settings(), &mut engine, &mut subsys);
    let last_max_vol = init_snap.max_volume.max(1);
    let mut last_latched_mzd_stream = None;
    if init_snap.seq != 0 {
        let mzd_stream =
            MzdAudioStream::try_from(init_snap.active_stream).unwrap_or(MzdAudioStream::Media);
        last_latched_mzd_stream = Some(mzd_stream);
        let kodo_stream = mzd_stream_to_kodo(mzd_stream);
        engine.handle_input(
            KodoInput::VolumeUiSync {
                display_stream: kodo_stream,
                latched_stream: kodo_stream,
                level: mzd_vol_to_kodo(init_snap.volume, last_max_vol),
                music_muted: (init_snap.flags & MzdFlags::MUTED) != 0,
                show_overlay: false,
                is_user_mute: false,
            },
            0.0,
        );
    }
    let power_sync = DisplayPowerSync::from_initial_snapshot(init_snap);
    subsys.set_audio_output_ready(power_sync.is_power_awake());
    if init_snap.scrim_alpha != 0 {
        engine.handle_input(
            KodoInput::SetNightScrim(f32::from(init_snap.scrim_alpha) / 255.0),
            0.0,
        );
    }
    let last_live_usb_try = init_snap.is_live_usb();
    if last_live_usb_try {
        engine.set_live_usb_try(true);
    }
    if init_snap.seq != 0 && init_snap.speed_kph_x10 != 0 {
        engine.handle_input(KodoInput::VehicleSpeedChanged(init_snap.speed_kph_x10), 0.0);
    }
    let last_battery_mv = (init_snap.seq != 0)
        .then(|| init_snap.battery_mv_opt())
        .flatten();
    if last_battery_mv.is_some() {
        engine.handle_input(KodoInput::BatteryVoltageUpdated(last_battery_mv), 0.0);
    }
    let display_cache = VehicleDisplayCache {
        last_night: init_snap.is_night_mode(),
        last_scrim: init_snap.scrim_alpha,
        last_live_usb_try,
        last_hud_hold: false,
        last_max_vol,
        last_latched_mzd_stream,
        last_battery_mv,
        last_utc_day: None,
    };
    (engine, subsys, power_sync, display_cache)
}
