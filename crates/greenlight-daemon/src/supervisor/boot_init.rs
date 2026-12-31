// SPDX-License-Identifier: GPL-3.0-or-later
//! Cold-boot [`SupervisorCtx`] initialization (Layer-1 connect, GLES2 open, real-time input pump,
//! backlight reveal) and deferred post-reveal startup of background subsystems.

use super::boot_waterfall::{
    BootWaterfall, ColdBootEngineConfig, classify_boot_reveal_mode, prepare_cold_boot_engine,
    should_start_deferred_boot_subsystems_for_frame,
};
use super::bt_pairing::{BtPairingSync, cached_paired_devices_to_bt};
use super::ctx::{
    BootRuntimeState, BtRuntimeState, SupervisorCtx, UsbAudioRuntimeState, VehicleDisplayCache,
    VehicleMotionCache,
};
use super::dev_sync::DevSyncController;
use super::env_flag_enabled;
use super::hal_bridge::HalBridge;
use super::input_dispatch::InputPipeline;
use super::power::{
    BacklightScaleSync, ColdBootBacklightConfig, DisplayPowerSync, resolve_audio_output_ready,
};
use super::settings_maint::{
    MaintSyncState, hydrate_kodo_and_subsys_from_settings, push_display_prefs_to_mzdd,
};
use super::vehicle_echo::VehicleStateEchoGuard;
use super::video::{ColdBootVideoConfig, InitialReverseSignal, VideoPresentationPipeline};
use crate::clock_sync::ClockSyncController;
use crate::guest_storage::{AsyncGuestStorageFlusher, GuestStorage};
use crate::input;
use crate::log_ts::mono_now_ms;
use crate::maps::MapRuntime;
use crate::media::UsbAudioPlayer;
use crate::mzd_adapter::{mzd_stream_to_kodo, mzd_vol_to_kodo};
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use crate::subsystems::{GuestSubsystems, button_router_config_from_env, try_load_oem_icons_in};
use greenlight_daemon::profiler::BootStage;
use greenlight_kodo::state::{KodoEngine, KodoInput, KodoVehicleState};
use greenlight_recorder::FlightEmitter;
use mzd_protocol::{
    AudioStream as MzdAudioStream, IgnitionState, PowerPhase, StateSnapshot, VehicleGear,
};
use std::sync::mpsc;
use std::thread;
#[cfg(target_os = "linux")]
use std::time::Duration;
use std::time::Instant;

impl SupervisorCtx {
    pub(super) fn init(exit_on_shutdown: bool) -> Result<Self, String> {
        let profile_stutters = env_flag_enabled("GREENLIGHT_PROFILE_STUTTERS");
        let boot_t = Instant::now();
        let ui_rec = FlightEmitter::new("daemon");
        let waterfall = BootWaterfall::new(FlightEmitter::new("daemon"));
        waterfall.emit_stage(BootStage::GreenlightdReady, Some("exec_mzd_guest"));

        let mut hal = HalBridge::connect_initial();
        let init_snap = hal.read_state();
        let storage = GuestStorage::open_from_env();
        gl_log!(
            "GREENLIGHT_GUEST_INIT: run_dir={} storage_dir={} mzd_connected={}",
            hal.run_dir().display(),
            storage.dir().display(),
            hal.is_connected()
        );

        let (mut engine, mut subsys, power_sync, init_display) =
            init_engine_from_snapshot(&init_snap, &storage);
        let mut dev_sync = DevSyncController::for_runtime(storage.dir().to_path_buf());
        engine.handle_input(
            KodoInput::DevSyncConfigSnapshot(dev_sync.config_snapshot()),
            0.0,
        );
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

        let video = VideoPresentationPipeline::open_cold_boot(
            &mut engine,
            ColdBootVideoConfig {
                initial_reverse: init_rev.then_some(InitialReverseSignal {
                    locked: init_cam_locked,
                    warming: init_cam_warming,
                }),
                paint_home_frame1,
                profile_stutters,
                boot_t,
            },
        )?;
        let input = InputPipeline::spawn(hal.run_dir().to_path_buf(), hal.take_input_client())?;

        let frame_detail = format!(
            "backend=kodo_gles2,exec_ms={}",
            boot_t.elapsed().as_millis()
        );
        waterfall.emit_stage(BootStage::DrmReady, Some(&frame_detail));
        waterfall.emit_custom("kodo_first_frame", Some(&frame_detail));

        let stealth_prewake_boot = power_sync.initial_should_sleep() && !init_rev;
        let mut backlight_scale = BacklightScaleSync::new();
        if let Some(cmd) = backlight_scale.initial_cold_boot_cmd(ColdBootBacklightConfig {
            boot_veil_active: engine.is_boot_veil_active(),
            init_rev,
            stealth_prewake_boot,
        }) {
            let _ = hal.send_hal(cmd);
        }

        let init_caps = video.guest_ready_caps();
        if !hal.signal_guest_ready(init_caps) {
            gl_warn!("MZD_GUEST_READY_INIT_SEND_ERR: caps=0x{init_caps:x}");
        }
        if hal.is_connected()
            && let Some(cmd) = dev_sync.take_initial_power_hold_cmd()
        {
            let _ = hal.send_hal(cmd);
        }
        let reveal_bl = hal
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
                engine.frame().carplay.live,
            );
        }
        if engine.is_cold_boot_reveal_armed() && !power_sync.initial_should_sleep() {
            engine.begin_cold_boot_reveal();
        }

        let bt_devices = cached_paired_devices_to_bt(&storage.settings().cached_paired_devices);
        let hydrating_from_cache = !storage.settings().cached_paired_devices.is_empty();
        let clock_sync = ClockSyncController::for_runtime(hal.run_dir());

        gl_log!("=== GREENLIGHT_CMU_SUPERVISOR_RUNNING ===");

        Ok(Self {
            ui_rec,
            waterfall,
            hal,
            video,
            input,
            storage,
            async_storage: None,
            camera_controls: Default::default(),
            engine,
            subsys,
            oem_icons_rx: None,
            continuity_bridge: None,
            map_rt: None,
            clock_sync,
            power_sync,
            backlight_scale,
            vehicle_state: KodoVehicleState::default(),
            vehicle_echo_guard: VehicleStateEchoGuard::default(),
            maint_sync: MaintSyncState::default(),
            boot: BootRuntimeState {
                boot_t,
                reveal_started_at: Instant::now(),
                deferred_boot_started: false,
                acc_on_reveal_emitted: !stealth_prewake_boot,
                drive_recorded_this_boot: false,
                exit_on_shutdown,
            },
            motion: initial_motion_cache(&init_snap),
            display_cache: init_display,
            bt: BtRuntimeState {
                devices: bt_devices,
                hydrating_from_cache,
                live_devices_authoritative: false,
                pairing: BtPairingSync::default(),
                pending_ssp_addr: None,
                active_connect_mac: None,
                last_active_carplay_mac: None,
            },
            fm_opt_in: std::env::var("GREENLIGHT_NATIVE_FM").as_deref() == Ok("1"),
            native_fm: super::fm::NativeFm::default(),
            usb_audio: UsbAudioRuntimeState::default(),
            dev_sync,
            last_1hz_sec: 0,
        })
    }

    /// Step 5a-0: One-shot post-reveal startup of deferred background subsystems strictly after
    /// the cold-boot First Breath reveal settles.
    pub(super) fn maybe_start_deferred_boot_subsystems(&mut self) {
        if self.boot.deferred_boot_started
            || !should_start_deferred_boot_subsystems_for_frame(
                self.engine.frame(),
                self.is_reverse_engaged(),
                self.boot.reveal_started_at.elapsed(),
            )
        {
            return;
        }
        self.boot.deferred_boot_started = true;
        {
            let (mzd, ack_tracker) = self.hal.parts_mut();
            push_display_prefs_to_mzdd(self.storage.settings(), mzd, ack_tracker);
        }

        let (oem_tx, oem_rx) = mpsc::sync_channel(1);
        let oem_run_dir = self.hal.run_dir().to_path_buf();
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
                        .set_oem_icons(try_load_oem_icons_in(self.hal.run_dir()));
                    None
                }
            };
        self.async_storage = Some(AsyncGuestStorageFlusher::spawn());
        self.video.start_deferred_ipc();

        let cb = ContinuityIpcBridge::connect_default();
        if cb.is_connected() {
            self.subsys.on_continuity_connected();
        }
        self.continuity_bridge = Some(cb);

        let mut rt = MapRuntime::spawn_native();
        rt.set_reverse_engaged(self.is_reverse_engaged());
        self.map_rt = Some(rt);
        self.usb_audio.player = Some(UsbAudioPlayer::new());
        input::spawn_control_udp_thread(self.input.clone_udp_queue());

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
            self.is_reverse_engaged(),
            self.boot.reveal_started_at.elapsed().as_millis()
        );
    }
}

fn initial_motion_cache(init_snap: &StateSnapshot) -> VehicleMotionCache {
    VehicleMotionCache {
        rev_override: false,
        last_rev_override: false,
        last_steer_x10: init_snap.steering_deg_x10,
        last_speed_kph_x10: init_snap.speed_kph_x10,
        last_vehicle_gear: VehicleGear::Unknown,
        last_parking_brake: false,
        last_ignition: IgnitionState::Run,
        ignition_observed: false,
        last_power_phase: if init_snap.seq != 0 {
            PowerPhase::try_from(init_snap.power_phase).unwrap_or(PowerPhase::Running)
        } else {
            PowerPhase::Running
        },
    }
}

pub(super) fn init_engine_from_snapshot(
    init_snap: &StateSnapshot,
    storage: &GuestStorage,
) -> (
    KodoEngine,
    GuestSubsystems,
    DisplayPowerSync,
    VehicleDisplayCache,
) {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(button_router_config_from_env(), None);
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
                music_muted: init_snap.is_muted(),
                show_overlay: false,
                is_user_mute: false,
            },
            0.0,
        );
    }
    let power_sync = DisplayPowerSync::from_initial_snapshot(init_snap);
    if power_sync.is_screen_blanked() {
        engine.snap_screen_off_curtain(true);
    }
    subsys.set_audio_output_ready(resolve_audio_output_ready(
        init_snap,
        power_sync.is_power_awake(),
        None,
    ));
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
        last_hal_audio_output_ready: None,
        last_battery_mv,
        last_utc_day: None,
    };
    (engine, subsys, power_sync, display_cache)
}
