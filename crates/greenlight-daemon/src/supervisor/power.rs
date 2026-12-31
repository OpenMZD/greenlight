// SPDX-License-Identifier: GPL-3.0-or-later
//! Display power wake/sleep synchronization (with starter-crank ride-through), hardware LVDS PWM
//! backlight choreography, HAL reconnect GuestReady resync, and shutdown CarPlay disconnect.

use super::FrameClock;
use super::boot_waterfall::{BootWaterfall, classify_boot_reveal_mode};
use super::vehicle_echo::{PendingHalAckTracker, send_hal_cmd_tracked, signal_guest_ready_tracked};
use crate::mzd_adapter::MzdGuestClient;
use crate::subsystems::GuestSubsystems;
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use greenlight_carplay::ContinuityCommand;
use greenlight_kodo::state::{KodoEngine, KodoFrameState, KodoInput, LifecycleOpState, Screen};
use mzd_protocol::{DisplayPowerMode, HalCommand, MzdFlags, StateSnapshot};

/// Inputs driving the initial pre-`CmdGuestReady` LVDS PWM backlight command.
#[derive(Debug, Clone, Copy)]
pub(super) struct ColdBootBacklightConfig {
    pub(super) boot_veil_active: bool,
    pub(super) init_rev: bool,
    pub(super) stealth_prewake_boot: bool,
}

/// Hardware TN-LVDS PWM backlight choreography (`CmdSetBacklightScale = 0x0119`).
///
/// Tracks the last transient multiplier sent to `mzdd` so we emit strictly on state edges (zero
/// 60 Hz socket spam) while guaranteeing:
/// - Cold Boot Veil (`!init_rev && !stealth_prewake`): unified `50%` Day & Night over `380 ms`
///   strictly BEFORE `CmdGuestReady` (starts LEDs smoothly from `0` with zero full-Day flash AND
///   zero CAN `night -> day` PWM rollercoaster, keeping the crest visible at low dim!).
/// - Cold Boot 0-Phone Home: `100%` over `280 ms` strictly BEFORE `CmdGuestReady`.
/// - Door-Open Stealth Pre-Wake (`!init_rev && stealth_prewake`): pins `0%` (`ramp_ms: 0`)
///   strictly BEFORE `CmdGuestReady` so `set_stealth_dark(false)` on ACC ON never flashes full-Day
///   PWM, holds `0%` across dark pre-IDR CarPlay wait, and ramps smoothly UP (`0 -> 50%` over
///   `380 ms` for Veil, `0 -> 100%` over `320 ms` when waking straight into live painted CarPlay,
///   or `0 -> 100%` over `280 ms` for 0-phone Home / modal).
/// - Veil -> CarPlay 2-stage choreography: holds unified `50%` through Stage A (`ExitingToCarPlay`,
///   `140 ms` crest fade to pure `#000000`), then ramps `50% -> 100%` over `320 ms` phase-locked
///   1:1 with Stage B lifting live painted CarPlay out of obsidian!
/// - Veil -> Home / modal / timeout / `bt_ready` empty: `100%` over `320 ms` phase-locked with
///   Home bloom.
/// - FMVSS 111 Reverse preempt: instant `100%` (`0 ms`), cleanly re-dimming over `240 ms` if
///   Reverse exits back into an active Boot Veil.
#[derive(Debug, Default)]
pub(super) struct BacklightScaleSync {
    last_sent_scale_pct: Option<u8>,
}

impl BacklightScaleSync {
    pub(super) const VEIL_SCALE_PCT: u8 = 50;
    pub(super) const FULL_SCALE_PCT: u8 = 100;

    pub(super) const VEIL_REVEAL_RAMP_MS: u16 = 380;
    pub(super) const HOME_REVEAL_RAMP_MS: u16 = 280;
    pub(super) const VEIL_EXIT_RAMP_MS: u16 = 320;
    pub(super) const REVERSE_TO_VEIL_RAMP_MS: u16 = 240;

    pub(super) const fn new() -> Self {
        Self {
            last_sent_scale_pct: None,
        }
    }

    const fn veil_scale_pct() -> u8 {
        Self::VEIL_SCALE_PCT
    }

    const fn is_in_veil_dim(ef: &KodoFrameState, in_rev: bool) -> bool {
        !in_rev
            && ef.awake
            && matches!(
                ef.boot_veil.phase,
                greenlight_kodo::state::BootVeilPhase::Active
                    | greenlight_kodo::state::BootVeilPhase::ExitingToCarPlay
            )
            && ef.confirm.active.is_none()
            && matches!(ef.lifecycle_op_visible, LifecycleOpState::Idle)
    }

    const fn is_holding_dark_cp_idr(ef: &KodoFrameState, in_rev: bool) -> bool {
        !in_rev
            && ef.awake
            && matches!(ef.screen, Screen::CarPlay)
            && ef.carplay.enter_from_boot_veil
            && !ef.carplay.video_ready
            && ef.confirm.active.is_none()
            && matches!(ef.lifecycle_op_visible, LifecycleOpState::Idle)
    }

    /// Compute the initial pre-`CmdGuestReady` backlight ramp command (strictly before Layer 1
    /// lifts the LVDS backlight so physical LEDs start smoothly from `0` with zero flash!).
    pub(super) fn initial_cold_boot_cmd(
        &mut self,
        cfg: ColdBootBacklightConfig,
    ) -> Option<HalCommand> {
        if cfg.init_rev {
            self.last_sent_scale_pct = Some(Self::FULL_SCALE_PCT);
            return None;
        }
        if cfg.stealth_prewake_boot {
            // Pin `mzdd`'s transient scale to `0%` strictly BEFORE `CmdGuestReady` so when ACC
            // turns ON (`set_stealth_dark(false)` -> `snap_awake()`), physical PWM remains 0
            // (zero full-Day flash!) until `sync_for_frame` ramps smoothly UP (`0 -> 50%`
            // over `380 ms` for Boot Veil, `0 -> 100%` over `320 ms` for pre-connected CarPlay
            // once IDR is ready, or `0 -> 100%` over `280 ms` for 0-phone Home). FMVSS 111
            // Reverse bypasses `scale_pct == 0` in 0 ms inside `mzdd`, and `on_shutdown_reset()`
            // resets `Some(0) -> 100%` on pre-wake timeout.
            self.last_sent_scale_pct = Some(0);
            return Some(HalCommand::SetBacklightScale {
                scale_pct: 0,
                ramp_ms: 0,
            });
        }
        if cfg.boot_veil_active {
            let scale_pct = Self::veil_scale_pct();
            self.last_sent_scale_pct = Some(scale_pct);
            Some(HalCommand::SetBacklightScale {
                scale_pct,
                ramp_ms: Self::VEIL_REVEAL_RAMP_MS,
            })
        } else {
            self.last_sent_scale_pct = Some(Self::FULL_SCALE_PCT);
            Some(HalCommand::SetBacklightScale {
                scale_pct: Self::FULL_SCALE_PCT,
                ramp_ms: Self::HOME_REVEAL_RAMP_MS,
            })
        }
    }

    /// Edge-triggered 60 Hz sync emitting `SetBacklightScale` strictly when desired scale changes.
    pub(super) fn sync_for_frame(
        &mut self,
        ef: &KodoFrameState,
        rev_hw: bool,
    ) -> Option<HalCommand> {
        let in_rev = rev_hw || ef.screen == Screen::Reverse;
        if !in_rev && !ef.awake && matches!(self.last_sent_scale_pct, None | Some(0)) {
            // Still asleep in Door-Open Stealth Pre-Wake before ACC ON (pinned at 0% PWM).
            return None;
        }
        if self.last_sent_scale_pct == Some(0) && Self::is_holding_dark_cp_idr(ef, in_rev) {
            // Door-Open Pre-Wake woke straight into CarPlay while first IDR is still arriving:
            // keep physical PWM cleanly at 0% until `carplay_video_ready` lifts live CarPlay!
            return None;
        }
        let desired = if Self::is_in_veil_dim(ef, in_rev) {
            Self::veil_scale_pct()
        } else {
            Self::FULL_SCALE_PCT
        };
        if self.last_sent_scale_pct == Some(desired) {
            return None;
        }
        let ramp_ms = if in_rev {
            0
        } else {
            match self.last_sent_scale_pct {
                None | Some(0) => {
                    if desired < Self::FULL_SCALE_PCT {
                        Self::VEIL_REVEAL_RAMP_MS
                    } else if ef.screen == Screen::CarPlay {
                        Self::VEIL_EXIT_RAMP_MS
                    } else {
                        Self::HOME_REVEAL_RAMP_MS
                    }
                }
                Some(prev) if prev < Self::FULL_SCALE_PCT && desired == Self::FULL_SCALE_PCT => {
                    Self::VEIL_EXIT_RAMP_MS
                }
                Some(_) => Self::REVERSE_TO_VEIL_RAMP_MS,
            }
        };
        self.last_sent_scale_pct = Some(desired);
        Some(HalCommand::SetBacklightScale {
            scale_pct: desired,
            ramp_ms,
        })
    }

    /// Re-sync backlight scale after an `mzdd` reconnect or late initial connect (`HalFrame::Hello`)
    /// before signaling `CmdGuestReady` (uses `ramp_ms: 0` so a mid-drive `mzdd` watchdog restart
    /// never dips brightness, while preserving a `0%` Door-Open Stealth Pre-Wake pin).
    pub(super) fn on_hal_reconnect(
        &mut self,
        ef: &KodoFrameState,
        rev_hw: bool,
    ) -> Option<HalCommand> {
        let in_rev = rev_hw || ef.screen == Screen::Reverse;
        if !in_rev && !ef.awake {
            if self.last_sent_scale_pct == Some(0) {
                return Some(HalCommand::SetBacklightScale {
                    scale_pct: 0,
                    ramp_ms: 0,
                });
            }
            self.last_sent_scale_pct = None;
            return None;
        }
        if self.last_sent_scale_pct == Some(0) && Self::is_holding_dark_cp_idr(ef, in_rev) {
            return Some(HalCommand::SetBacklightScale {
                scale_pct: 0,
                ramp_ms: 0,
            });
        }
        let desired = if Self::is_in_veil_dim(ef, in_rev) {
            Self::veil_scale_pct()
        } else {
            Self::FULL_SCALE_PCT
        };
        self.last_sent_scale_pct = Some(desired);
        Some(HalCommand::SetBacklightScale {
            scale_pct: desired,
            ramp_ms: 0,
        })
    }

    /// Reset transient scale cleanly on shutdown if currently dimmed (including stealth `0%` pin).
    pub(super) fn on_shutdown_reset(&mut self) -> Option<HalCommand> {
        if self
            .last_sent_scale_pct
            .is_some_and(|p| p < Self::FULL_SCALE_PCT)
        {
            self.last_sent_scale_pct = Some(Self::FULL_SCALE_PCT);
            Some(HalCommand::SetBacklightScale {
                scale_pct: Self::FULL_SCALE_PCT,
                ramp_ms: 0,
            })
        } else {
            None
        }
    }
}

/// Re-sync transient backlight scale and signal `CmdGuestReady` on `HalFrame::Hello` strictly when
/// this `hal.sock` connection has NOT already sent `CmdGuestReady` (genuine `mzdd` reconnect or
/// late initial connect).
pub(super) fn handle_hal_hello_guest_ready(
    mzd: &mut MzdGuestClient,
    tracker: &mut PendingHalAckTracker,
    backlight_scale: &mut BacklightScaleSync,
    ef: &KodoFrameState,
    rev_hw: bool,
    caps: u32,
) {
    if !mzd.is_guest_ready_sent() {
        if let Some(cmd) = backlight_scale.on_hal_reconnect(ef, rev_hw)
            && send_hal_cmd_tracked(mzd, tracker, cmd).is_none()
        {
            gl_warn!("MZD_BACKLIGHT_SCALE_RECONNECT_SEND_ERR: hal disconnected");
        }
        if !signal_guest_ready_tracked(mzd, tracker, caps) {
            gl_warn!("MZD_GUEST_READY_RECONNECT_SEND_ERR: caps=0x{caps:x}");
        }
    }
}

/// Inputs for applying an ignition/display wake or sleep edge.
#[derive(Clone, Copy)]
pub(super) struct PowerWakeInput<'a> {
    pub(super) awake: bool,
    pub(super) rev_hw: bool,
    pub(super) dmabuf_live: bool,
    pub(super) clock: FrameClock,
    pub(super) snap: &'a StateSnapshot,
    pub(super) day_brightness_pct: u8,
}

/// Resolve authoritative Layer-1 external audio sink readiness from `state.shm`
/// (`MzdFlags::HAS_AUDIO_OUTPUT_READY`) combined with local display-power readiness so pre-`0.4.9`
/// daemons keep Stealth Pre-Wake / Quiescing parity while `0.4.9+` daemons stay `false` on
/// bare-bench CMUs or while TAU is still booting.
pub(super) fn resolve_audio_output_ready(snap: &StateSnapshot, power_awake: bool) -> bool {
    if !power_awake {
        return false;
    }
    if snap.seq != 0 && snap.is_valid_header() && snap.has_flag(MzdFlags::HAS_AUDIO_OUTPUT_READY) {
        snap.is_audio_output_ready()
    } else {
        true
    }
}

/// Apply an ignition/display `WakeSleep` edge across `KodoEngine`, `GuestSubsystems` (Door-Open
/// Stealth Pre-Wake -> direct CarPlay / Boot Veil focus sync), and one-shot reveal diagnostics
/// (`acc_on_reveal` + `GREENLIGHT_BOOT_REVEAL`).
pub(super) fn apply_power_wake_sleep(
    input: PowerWakeInput<'_>,
    acc_on_reveal_emitted: &mut bool,
    waterfall: &BootWaterfall,
    engine: &mut KodoEngine,
    subsys: &mut GuestSubsystems,
) {
    let was_awake = engine.frame().awake;
    engine.handle_input(
        KodoInput::WakeSleep { awake: input.awake },
        input.clock.elapsed_s,
    );
    if input.awake {
        subsys.set_audio_output_ready(resolve_audio_output_ready(input.snap, true));
    }
    if input.awake && !was_awake {
        subsys.on_wake_from_sleep(input.clock.now_ms, engine, input.clock.elapsed_s);
        if !*acc_on_reveal_emitted {
            *acc_on_reveal_emitted = true;
            let wake_bl = input.snap.backlight_pct.max(input.day_brightness_pct);
            waterfall.emit_custom("acc_on_reveal", Some(&format!("brightness_pct={wake_bl}")));
            let mode = classify_boot_reveal_mode(engine.frame(), input.rev_hw);
            gl_log!(
                "GREENLIGHT_BOOT_REVEAL: mode={} paired={} cp_live={} dmabuf={}",
                mode.as_str(),
                engine.paired_devices().len(),
                engine.frame().carplay.live,
                input.dmabuf_live,
            );
        }
    }
}

/// Edge-tracked Display `SCREEN_OFF` and Layer-1 [`DisplayPowerMode`] wake synchronizer.
///
/// Consumes Layer-1's authoritative [`DisplayPowerMode`] (`Awake | StealthDark | Quiescing`,
/// which already absorbs transient `< 3 s` starter-crank `AccOffDebounce` dips as `Awake`),
/// prevents unrelated `HalEvent::Power` / `HalEvent::Display` updates from waking a manually
/// blanked screen, and guarantees zero-touch wake on:
/// - `DisplayPowerMode::is_awake()` transitions `false -> true`
/// - Layer-1 `SCREEN_OFF` transitions `true -> false` while awake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DisplayPowerSync {
    mode: DisplayPowerMode,
    screen_blanked: bool,
}

impl DisplayPowerSync {
    pub(super) fn from_initial_snapshot(init_snap: &StateSnapshot) -> Self {
        let screen_blanked = (init_snap.flags & MzdFlags::SCREEN_OFF) != 0;
        let mode = if init_snap.seq == 0 {
            DisplayPowerMode::Awake
        } else {
            init_snap.display_power_mode()
        };
        Self {
            mode,
            screen_blanked,
        }
    }

    #[cfg(test)]
    #[inline]
    pub(super) const fn mode(&self) -> DisplayPowerMode {
        self.mode
    }

    #[inline]
    pub(super) const fn is_screen_blanked(&self) -> bool {
        self.screen_blanked
    }

    pub(super) const fn initial_should_sleep(&self) -> bool {
        !self.mode.is_awake() || self.screen_blanked
    }

    pub(super) const fn is_power_awake(&self) -> bool {
        self.mode.is_awake()
    }

    /// Synchronize power-awake state when `HalEvent::ShutdownRequested` fires directly (e.g.
    /// ahead of `HalEvent::Power { display_power_mode: Quiescing, .. }`), so a subsequent
    /// cancelled-quiesce `Awake` event observes a clean `false -> true` wake edge.
    pub(super) fn on_shutdown_requested(&mut self) {
        self.mode = DisplayPowerMode::Quiescing;
    }

    pub(super) fn on_screen_off_observed(
        &mut self,
        screen_off: bool,
        snap: &StateSnapshot,
    ) -> bool {
        let woke = self.screen_blanked && !screen_off;
        self.screen_blanked = screen_off;
        let power_awake = if snap.seq == 0 {
            self.mode.is_awake()
        } else {
            snap.display_power_mode().is_awake()
        };
        if woke && power_awake {
            self.mode = DisplayPowerMode::Awake;
            return true;
        }
        false
    }

    pub(super) fn on_power_event(
        &mut self,
        mode: DisplayPowerMode,
        snap: &StateSnapshot,
    ) -> (Option<bool>, bool) {
        let prev_awake = self.mode.is_awake();
        self.mode = mode;
        if !mode.is_awake() {
            if prev_awake {
                (Some(false), false)
            } else {
                (None, false)
            }
        } else if !prev_awake {
            let clear_screen_off = (snap.flags & MzdFlags::SCREEN_OFF) != 0 || self.screen_blanked;
            (Some(true), clear_screen_off)
        } else {
            (None, false)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ShutdownDisconnectOutcome {
    /// `true` when `DisconnectSession` was accepted on a connected `cprxd` control socket.
    pub(super) sent_disconnect: bool,
    /// `true` when the active Continuity Unix connection dropped on write error.
    pub(super) unix_dropped: bool,
}

/// Immediately transmit `ContinuityCommand::DisconnectSession { clear_bt_last: false, bt_mac: None }`
/// to `cprxd` during `HalEvent::ShutdownRequested` (ACC OFF / quiesce) so CarPlay sends RTSP
/// `TEARDOWN` and suppresses BT paging before `CmdPowerdownReady` tears down `hostapd` & `wlan0`,
/// while preserving `bt-last.txt` for the next ACC ON.
pub(super) fn send_shutdown_carplay_disconnect(
    continuity_bridge: Option<&mut ContinuityIpcBridge>,
    now_ms: u64,
) -> ShutdownDisconnectOutcome {
    let Some(cb) = continuity_bridge else {
        return ShutdownDisconnectOutcome::default();
    };
    let was_connected = cb.is_connected();
    let dropped_disc = cb.send_command(
        now_ms,
        ContinuityCommand::DisconnectSession {
            clear_bt_last: false,
            bt_mac: None,
        },
    );
    let dropped_ready = cb.send_command(
        now_ms,
        ContinuityCommand::SetAudioOutputReady { ready: false },
    );
    ShutdownDisconnectOutcome {
        sent_disconnect: was_connected && !dropped_disc,
        unix_dropped: dropped_disc || dropped_ready,
    }
}
