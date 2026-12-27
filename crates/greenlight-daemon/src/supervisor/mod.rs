// SPDX-License-Identifier: GPL-3.0-or-later
//! Greenlight OS Pure Layer-2 Guest 60 FPS Compositor & Event Loop (`PROTOCOL_V1.md`).
//!
//! Consumes `mzd-kit` Layer-1 services exclusively over `/run/mzd/*`:
//! - `/run/mzd/state.shm`: `< 50 ns` zero-syscall 60 Hz hardware state seqlock.
//! - `/run/mzd/input.sock`: 16-byte binary 100 Hz touch, rotary & 18-key stream (zero JSON).
//! - `/run/mzd/hal.sock`: binary C-ABI + TLV control, semantic `EvtVolumeUi`, BT, RDS, HUD & power.
//! - `/run/mzd/camera.sock` & `/run/mzd/video.sock`: L1-bound `SOCK_SEQPACKET` DMABUF clients
//!   (`greenlightd` connects strictly as a client; `/run/mzd/camera.shm` opened strictly read-only).
//! - `$MZD_DRM_DEVICE`: Vivante GC2000 `etnaviv` GLES2 (`KodoGlesHost`) or `CpuDrmDisplay`.
//! - `$MZD_GUEST_DIR`: atomic crash-safe Guest settings store (`GuestStorage`).
//! - `/run/cprxd/{control,hid}.sock`: `cprxd`-bound CarPlay sidecar client (`IPC_V1.md`).

mod boot_init;
mod boot_waterfall;
mod bt_actions;
mod bt_pairing;
mod camera_video;
mod carplay_video;
mod ctx;
mod display_backend;
mod drm_flip;
mod frame_telemetry;
mod hal_dispatch;
mod hal_lifecycle;
mod input_dispatch;
mod kodo_actions;
mod power;
mod present;
mod settings_maint;
mod shm_sync;
mod udp_control;
mod vehicle_echo;

#[cfg(test)]
mod tests;

use crate::log_ts::mono_now_ms;
use ctx::SupervisorCtx;
use greenlight_kodo::state::Screen;
use mzd_protocol::MzdFlags;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(super) static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_term_signals() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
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
pub fn run_cmu_supervisor(exit_on_shutdown: bool) {
    install_term_signals();
    elevate_compositor_thread_nice();

    let mut ctx = SupervisorCtx::init(exit_on_shutdown);
    let mut last_frame = Instant::now();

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

        ctx.poll_in_flight_demand_flip();
        ctx.maybe_start_deferred_boot_subsystems();
        ctx.reconnect_channels();

        let snap = ctx.poll_shm_and_drm_reclaim(clock);
        ctx.drain_and_dispatch_hal(clock, &snap);
        ctx.poll_continuity_and_icons(clock);

        let (mut cp_vid, cam_vid) = ctx.drain_and_bind_video(clock, &snap);
        let screen_off =
            (snap.flags & MzdFlags::SCREEN_OFF) != 0 || (snap.flags & MzdFlags::STEALTH_DARK) != 0;
        ctx.process_input_and_udp(clock, screen_off);

        let in_live_carplay = ctx.step_kodo_and_flush(dt, clock, screen_off);
        ctx.update_camera_shm_and_edge_luma(clock, cam_vid, in_live_carplay);
        ctx.tick_1hz_housekeeping(clock);

        ctx.present_and_pace(clock, now, &mut cp_vid, cam_vid, in_live_carplay);
        ctx.log_fps_if_due(&cp_vid, in_live_carplay);
    }

    ctx.shutdown_cleanup();
}
