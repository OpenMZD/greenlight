// SPDX-License-Identifier: GPL-3.0-or-later
//! Greenlight OS Pure Layer-2 Guest 60 FPS Compositor & Event Loop (`PROTOCOL_V1.md`).
//!
//! Consumes `mzd-kit` Layer-1 services exclusively over `/run/mzd/*`:
//! - `/run/mzd/state.shm`: `< 50 ns` zero-syscall 60 Hz hardware state seqlock.
//! - `/run/mzd/input.sock`: 16-byte binary 100 Hz touch, rotary & 18-key stream (zero JSON).
//! - `/run/mzd/hal.sock`: binary C-ABI + TLV control, semantic `EvtVolumeUi`, BT, RDS, HUD & power.
//! - `/run/mzd/camera.sock` & `/run/mzd/video.sock`: L1-bound `SOCK_SEQPACKET` DMABUF clients
//!   (`greenlightd` connects strictly as a client; `/run/mzd/camera.shm` opened strictly read-only).
//! - `$MZD_DRM_DEVICE`: Vivante GC2000 `etnaviv` GLES2 (`KodoGlesHost`).
//! - `$MZD_GUEST_DIR`: atomic crash-safe Guest settings store (`GuestStorage`).
//! - `/run/cprxd/{control,hid}.sock`: `cprxd`-bound CarPlay sidecar client (`IPC_V1.md`).

mod boot_init;
mod boot_waterfall;
mod bt_actions;
mod bt_fault;
mod bt_pairing;
mod ctx;
mod dev_sync;
mod display_backend;
mod drm_flip;
mod hal_bridge;
mod hal_dispatch;
mod hal_lifecycle;
mod input_dispatch;
mod kodo_actions;
mod power;
mod settings_maint;
mod shm_sync;
mod udp_control;
mod vehicle_echo;
mod video;

#[cfg(test)]
mod tests;

use crate::input::UiEvent;
use crate::log_ts::mono_now_ms;
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use ctx::SupervisorCtx;
use greenlight_carplay::ContinuityEvent;
use greenlight_kodo::state::{KodoAction, Screen};
use mzd_protocol::{DisplayPowerMode, HalFrame, MzdFlags, MzdInputEvent};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use video::{ExternalPollFds, PresentFrameInputs, VideoDrainRefs, VideoExternalRefs};

pub(super) static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_term_signals() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    // SAFETY: `on_term_signal` is an async-signal-safe `AtomicBool::store`.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_term_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        let _ = libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        let _ = libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

/// Shared monotonic timestamps captured once at the start of each 60 Hz compositor tick.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrameClock {
    pub(super) now: Instant,
    pub(super) now_ms: u64,
    pub(super) elapsed_s: f64,
}

/// Reusable per-tick event scratch vectors owned by the outer loop so `SupervisorCtx` never needs
/// `std::mem::take` / put-back dances to borrow buffers disjointly.
struct LoopScratch {
    hal_batch: Vec<HalFrame>,
    cont_batch: Vec<ContinuityEvent>,
    kodo_actions: Vec<KodoAction>,
    input_batch: Vec<MzdInputEvent>,
    udp_batch: Vec<UiEvent>,
}

impl LoopScratch {
    fn new() -> Self {
        Self {
            hal_batch: Vec::with_capacity(32),
            cont_batch: Vec::with_capacity(16),
            kodo_actions: Vec::with_capacity(16),
            input_batch: Vec::with_capacity(64),
            udp_batch: Vec::with_capacity(16),
        }
    }
}

pub(super) fn resolve_camera_shm_path() -> PathBuf {
    if let Some(p) = std::env::var_os("MZD_CAM_SHM").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    mzd_protocol::default_camera_shm_path()
}

pub(super) const fn screen_label(screen: Screen) -> &'static str {
    match screen {
        Screen::Home => "Home",
        Screen::Settings => "Settings",
        Screen::Fm => "Fm",
        Screen::Maps => "Maps",
        Screen::Vehicle => "Vehicle",
        Screen::CarPlayStandby => "CarPlayStandby",
        Screen::CarPlay => "CarPlay",
        Screen::Reverse => "Reverse",
    }
}

pub(super) fn env_flag_enabled(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Best-effort priority elevation for the 60 Hz compositor thread on Linux (`nice = -5`:
/// strictly above `nice 0 / +10` background tasks, cleanly below real-time audio/VPU/LVDS workers).
fn elevate_compositor_thread_nice() {
    #[cfg(target_os = "linux")]
    unsafe {
        if libc::setpriority(libc::PRIO_PROCESS, 0, -5) == 0 {
            gl_log!("GREENLIGHT_THREAD_NICE: nice=-5");
        }
    }
}

/// Entrypoint for `greenlightd --cmu`: pure Layer-2 60 FPS Guest loop over `/run/mzd/*`
/// (runs identically on Mazda Connect Gen-1 hardware and inside `mzd-vm` on macOS/Linux).
pub fn run_cmu_supervisor(exit_on_shutdown: bool) -> Result<(), String> {
    install_term_signals();
    elevate_compositor_thread_nice();

    let mut ctx = SupervisorCtx::init(exit_on_shutdown)?;
    let mut scratch = LoopScratch::new();
    let mut last_frame = Instant::now();

    let mut loop_err: Option<String> = None;

    while !STOP_REQUESTED.load(Ordering::SeqCst) {
        let now = Instant::now();
        let dt = now
            .duration_since(last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        last_frame = now;
        let clock = FrameClock {
            now,
            now_ms: mono_now_ms(),
            elapsed_s: ctx.boot.boot_t.elapsed().as_secs_f64(),
        };

        ctx.video.poll_in_flight(VideoExternalRefs {
            engine: &ctx.engine,
            run_dir: ctx.hal.run_dir(),
            waterfall: &ctx.waterfall,
            ui_rec: &ctx.ui_rec,
        });
        ctx.maybe_start_deferred_boot_subsystems();
        ctx.reconnect_channels();

        let snap = match ctx.poll_shm_and_drm_reclaim(clock) {
            Ok(snap) => snap,
            Err(e) => {
                loop_err = Some(e);
                break;
            }
        };
        ctx.drain_and_dispatch_hal(clock, &snap, &mut scratch.hal_batch);
        ctx.poll_dev_sync(clock);
        ctx.poll_continuity_and_icons(clock, &mut scratch.cont_batch);

        let (mut cp_vid, cam_vid, cp_edge) = ctx.video.drain_and_bind_video(
            clock,
            &snap,
            &mut VideoDrainRefs {
                last_night: ctx.display_cache.last_night,
                power_awake: ctx.power_sync.is_power_awake(),
                bt_devices: &ctx.bt.devices,
                active_connect_mac: ctx.bt.active_connect_mac.as_deref(),
                engine: &mut ctx.engine,
                subsys: &mut ctx.subsys,
                storage: &mut ctx.storage,
                run_dir: ctx.hal.run_dir(),
                waterfall: &ctx.waterfall,
                ui_rec: &ctx.ui_rec,
            },
        );
        if cp_edge.became_live {
            ctx.input.reset_hid_session_log();
            ctx.bt.last_active_carplay_mac = cp_edge.resolved_active_mac;
            ctx.bt.active_connect_mac = None;
            if let Some(ref mac) = ctx.bt.last_active_carplay_mac
                && matches!(
                    ctx.subsys.active_carplay_transport(),
                    crate::subsystems::ActiveCarPlayTransport::Wireless { bt_mac: None }
                )
            {
                ctx.engine.set_carplay_session_identity(
                    greenlight_kodo::state::CarPlaySessionIdentity::Wireless {
                        bt_mac: Some(greenlight_kodo::state::StackStr::from_str_trunc(mac)),
                    },
                );
            }
        } else if cp_edge.became_inactive {
            ctx.input.reset_hid_session_log();
            ctx.bt.last_active_carplay_mac = None;
        }
        let carplay_live_now = ctx.video.is_carplay_live() || ctx.subsys.modes.carplay_connected();
        ctx.bt
            .pairing
            .sync_carplay_live(carplay_live_now, &mut ctx.engine, clock.elapsed_s);

        let screen_off = (snap.flags & MzdFlags::SCREEN_OFF) != 0
            || snap.display_power_mode() == DisplayPowerMode::StealthDark;
        ctx.process_input_and_udp(
            clock,
            screen_off,
            &mut scratch.input_batch,
            &mut scratch.udp_batch,
        );

        let in_live_carplay =
            ctx.step_kodo_and_flush(dt, clock, screen_off, &mut scratch.kodo_actions);
        ctx.video.update_camera_shm_and_edge_luma(
            clock,
            cam_vid,
            in_live_carplay,
            &mut ctx.engine,
            &ctx.ui_rec,
        );
        ctx.tick_1hz_housekeeping(clock);

        if let Some(ref mut rt) = ctx.map_rt {
            rt.poll_loader(&mut ctx.engine, clock.elapsed_s);
            rt.sync_carplay_tbt_owner(
                ctx.subsys.is_carplay_tbt_active(),
                &mut ctx.engine,
                clock.elapsed_s,
            );
        }
        let map_frame = ctx
            .map_rt
            .as_mut()
            .and_then(|rt| rt.prepare_viewport_frame(&ctx.engine));
        let ext_fds = ExternalPollFds {
            ui_wake_fd: ctx.input.wake_raw_fd(),
            hal_fd: ctx.hal.hal_raw_fd(),
            continuity_fd: ctx
                .continuity_bridge
                .as_ref()
                .and_then(ContinuityIpcBridge::raw_fd),
        };
        ctx.video.present_and_pace(
            &mut cp_vid,
            PresentFrameInputs {
                frame_start: now,
                in_live_carplay,
                map_frame,
                ext_fds,
                hal: &ctx.hal,
                ext: VideoExternalRefs {
                    engine: &ctx.engine,
                    run_dir: ctx.hal.run_dir(),
                    waterfall: &ctx.waterfall,
                    ui_rec: &ctx.ui_rec,
                },
            },
        );
        ctx.video
            .log_fps_if_due(&ctx.engine, &cp_vid, in_live_carplay);
    }

    ctx.shutdown_cleanup();
    match loop_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}
