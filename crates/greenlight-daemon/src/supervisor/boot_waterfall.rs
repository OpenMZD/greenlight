// SPDX-License-Identifier: GPL-3.0-or-later
//! Boot waterfall diagnostics, cold-boot engine initialization, warmed-marker stamping,
//! and crash-safe storage flush barriers.

use crate::guest_storage::{AsyncGuestStorageFlusher, GuestStorage};
use greenlight_daemon::profiler::{BootProfiler, BootStage};
use greenlight_kodo::state::{KodoEngine, KodoFrameState, LifecycleOpState, Screen};
use greenlight_recorder::{FlightEmitter, FlightEvent};
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

/// One-line reveal path classifier for `GREENLIGHT_BOOT_REVEAL` drive diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BootRevealMode {
    BootVeil,
    PrewakeDirectCarPlay,
    HomeZeroPhone,
    Reverse,
    Modal,
}

impl BootRevealMode {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::BootVeil => "boot_veil",
            Self::PrewakeDirectCarPlay => "prewake_direct_carplay",
            Self::HomeZeroPhone => "home_0phone",
            Self::Reverse => "reverse",
            Self::Modal => "modal",
        }
    }
}

pub(super) fn classify_boot_reveal_mode(ef: &KodoFrameState, rev_hw: bool) -> BootRevealMode {
    if rev_hw || ef.screen == Screen::Reverse {
        BootRevealMode::Reverse
    } else if ef.confirm.active.is_some()
        || !matches!(ef.lifecycle_op_visible, LifecycleOpState::Idle)
        || ef.pairing.session.is_active()
    {
        BootRevealMode::Modal
    } else if ef.screen == Screen::CarPlay {
        BootRevealMode::PrewakeDirectCarPlay
    } else if ef.boot_veil.phase == greenlight_kodo::state::BootVeilPhase::Active {
        BootRevealMode::BootVeil
    } else {
        BootRevealMode::HomeZeroPhone
    }
}

/// Returns `true` when post-Frame-1 background subsystems (`gl-oem-icons`, `MapRuntime`,
/// `UsbAudioPlayer`, `gl-usb-scan`, DMABUF/Continuity/UDP sockets) may initialize without stealing
/// CPU or eMMC bandwidth from the 520 ms 4-stage First Breath cold-boot reveal animation.
pub(super) fn should_start_deferred_boot_subsystems(
    wake: f32,
    awake: bool,
    rev_hw: bool,
    reveal_elapsed: Duration,
) -> bool {
    rev_hw || !awake || wake >= 0.995 || reveal_elapsed >= Duration::from_millis(650)
}

pub(super) fn should_start_deferred_boot_subsystems_for_frame(
    ef: &KodoFrameState,
    rev_hw: bool,
    reveal_elapsed: Duration,
) -> bool {
    if ef.boot_veil.phase == greenlight_kodo::state::BootVeilPhase::Active && ef.awake && !rev_hw {
        return ef.boot_veil.elapsed_s >= greenlight_kodo::state::BOOT_VEIL_REVEAL_FADE_SECS
            || reveal_elapsed >= Duration::from_millis(280);
    }
    should_start_deferred_boot_subsystems(ef.wake, ef.awake, rev_hw, reveal_elapsed)
}

pub(super) struct BootWaterfall {
    pub(super) seen: Mutex<HashSet<&'static str>>,
    emitter: FlightEmitter,
}

impl BootWaterfall {
    pub(super) fn new(emitter: FlightEmitter) -> Self {
        Self {
            seen: Mutex::new(HashSet::new()),
            emitter,
        }
    }

    fn claim(&self, stage_name: &'static str) -> bool {
        self.seen
            .lock()
            .map(|mut s| s.insert(stage_name))
            .unwrap_or(false)
    }

    pub(super) fn emit_stage(&self, stage: BootStage, detail: Option<&str>) {
        if !self.claim(stage.as_str()) {
            return;
        }
        let ts_us = greenlight_recorder::mono_us();
        println!("{}", BootProfiler::format_log_line(stage, ts_us, detail));
        self.emitter.emit(FlightEvent::BootStage {
            stage: stage.as_str().into(),
            detail: detail.map(str::to_string),
        });
    }

    pub(super) fn emit_custom(&self, stage: &'static str, detail: Option<&str>) {
        if !self.claim(stage) {
            return;
        }
        let ts_us = greenlight_recorder::mono_us();
        match detail {
            Some(d) => println!("BOOT_STAGE stage={stage} ts_us={ts_us} detail={d}"),
            None => println!("BOOT_STAGE stage={stage} ts_us={ts_us}"),
        }
        self.emitter.emit(FlightEvent::BootStage {
            stage: stage.into(),
            detail: detail.map(str::to_string),
        });
    }
}

/// Atomically create `<run_dir>/guest-warmed` once all deferred Kodo shaders/FBOs/VBOs have
/// warmed and rendered at least 1 post-warm frame (faulting hot `.text`/`.rodata` pages cleanly
/// into RAM) so `/init` can release `mmcblk0p4 remount,rw` and `mzd-vpu` prewarm without
/// stalling `greenlightd`!
///
/// Best-effort no-op (`Ok(false)`) when `run_dir` does not exist (desktop/headless tests);
/// uses `create_new(true)` + atomic `rename(2)` so symlinks can never be followed or clobbered.
pub(super) fn stamp_guest_warmed_marker(run_dir: &std::path::Path) -> std::io::Result<bool> {
    if !run_dir.is_dir() {
        return Ok(false);
    }
    let pid = std::process::id();
    let final_path = run_dir.join("guest-warmed");
    let tmp_path = run_dir.join(format!(".guest-warmed.{pid}.tmp"));
    let _ = std::fs::remove_file(&tmp_path);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    if let Err(e) = std::io::Write::write_all(&mut f, format!("pid={pid}\n").as_bytes()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(true)
}

/// Emit `BOOT_STAGE stage=kodo_warmed` and `GREENLIGHT_KODO_WARMED` **strictly BEFORE** atomically
/// stamping `<run_dir>/guest-warmed`!
///
/// Ordering invariant: stamping `<run_dir>/guest-warmed` immediately wakes `/init` to run
/// `mount -o remount,rw /` (`mmcblk0p4` cold first-write block ~450-690 ms). Running
/// `waterfall.emit_custom("kodo_warmed", ...)` and `gl_log!("GREENLIGHT_KODO_WARMED: ...")` FIRST
/// guarantees their `.text`/`.rodata` pages are already faulted and emitted BEFORE `/init` touches
/// `mmcblk0p4`, eliminating post-stamp demand-page stalls.
pub(super) fn emit_guest_warmed_once_with(
    waterfall: &BootWaterfall,
    run_dir: &std::path::Path,
    backend_tag: &str,
    elapsed_ms: u128,
    mut stamp_fn: impl FnMut(&std::path::Path) -> std::io::Result<bool>,
) {
    let marker_path = run_dir.join("guest-warmed");
    let will_stamp = run_dir.is_dir();
    waterfall.emit_custom(
        "kodo_warmed",
        Some(&format!("backend={backend_tag},exec_ms={elapsed_ms}")),
    );
    gl_log!(
        "GREENLIGHT_KODO_WARMED: elapsed_ms={elapsed_ms} backend={backend_tag} stamping={will_stamp} marker={}",
        marker_path.display()
    );
    if let Err(e) = stamp_fn(run_dir) {
        gl_warn!(
            "GREENLIGHT_KODO_WARMED_MARKER_ERR: elapsed_ms={elapsed_ms} marker={} err={e}",
            marker_path.display()
        );
    }
}

pub(super) fn emit_guest_warmed_once(
    waterfall: &BootWaterfall,
    run_dir: &std::path::Path,
    backend_tag: &str,
    elapsed_ms: u128,
) {
    emit_guest_warmed_once_with(
        waterfall,
        run_dir,
        backend_tag,
        elapsed_ms,
        stamp_guest_warmed_marker,
    );
}

/// Single crash-safe storage flush barrier shared across `ShutdownRequested`, `RebootStock`,
/// `EnterBootMenu`, `UsbUpdate`, `UsbOsUpdate`, and clean exit: waits for any in-flight async
/// write AND actively retries any prior transient async failure (e.g. early-boot `EROFS`).
pub(super) fn flush_guest_storage_barrier(
    async_storage: &mut Option<AsyncGuestStorageFlusher>,
    storage: &mut GuestStorage,
) -> std::io::Result<bool> {
    match async_storage.as_mut() {
        Some(flusher) => flusher.flush_sync(storage),
        None => storage.flush(),
    }
}

/// Initial hardware state snapshot driving `prepare_cold_boot_engine()`.
#[derive(Debug, Clone, Copy)]
pub(super) struct ColdBootEngineConfig {
    pub(super) init_rev: bool,
    pub(super) init_cam_locked: bool,
    pub(super) init_cam_warming: bool,
    pub(super) initial_should_sleep: bool,
}

/// Configure `KodoEngine` initial boot state strictly before `DisplayBackend::open()`:
/// - `init_rev`: FMVSS 111 `< 20 ms` cold Reverse fast path (`paint_frame1 = false`).
/// - `initial_should_sleep`: snap `awake = false, wake = 0.0` immediately (`enter_cold_stealth_sleep`)
///   so Door-Open Stealth Pre-Wake paints pure `#000000` Frame 0 with 0 shaders / 0 draw calls,
///   and arm Boot Veil for ACC-ON wake when paired phones exist.
/// - Cold boot with paired phone(s): arm the Sculpted Mazda Crest Boot Veil (`try_arm_boot_veil`)
///   so Frame 1 swaps the Veil strictly before `backlight_revealed` (zero Home flash!).
/// - Cold boot with 0 paired phones: call `arm_cold_boot_reveal()` so `DisplayBackend::open()` paints
///   Frame 0 black modeset -> Frame 1 pre-warmed mist/horizon with the 520 ms First Breath reveal!
pub(super) fn prepare_cold_boot_engine(engine: &mut KodoEngine, cfg: ColdBootEngineConfig) -> bool {
    if cfg.init_rev {
        engine.enter_cold_reverse_boot(cfg.init_cam_locked, cfg.init_cam_warming);
        false
    } else if cfg.initial_should_sleep {
        engine.enter_cold_stealth_sleep();
        engine.arm_boot_veil_for_wake();
        false
    } else if engine.try_arm_boot_veil() {
        true
    } else {
        engine.arm_cold_boot_reveal();
        true
    }
}
