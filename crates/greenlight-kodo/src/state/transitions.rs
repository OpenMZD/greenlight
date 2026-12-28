//! Typed `Greenlight <-> CarPlay` optical transition (`CarPlayTransition`) and
//! display wake/sleep reveal/exhale lifecycle (`SleepLifecycle`) state machines.
//!
//! Replaces 15 overlapping CarPlay transition and wake/sleep booleans + timers with
//! mutually exclusive, zero-allocation `Copy` enums.

use super::{
    ACC_OFF_EXHALE_SECS, CARPLAY_ENTER_HOLD_TIMEOUT_SECS, CARPLAY_EXIT_SECS, CARPLAY_UNBLUR_SECS,
    Screen, WAKE_REVEAL_SECS, acc_off_exhale_wake, ease_out_cubic,
};

/// Exclusive state machine for `Greenlight <-> CarPlay` optical rack-focus transitions.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum CarPlayTransition {
    /// Not actively animating into or out of CarPlay (native screens or pre-video state).
    #[default]
    Idle,
    /// Entering `Screen::CarPlay`: either awaiting the first live IDR (bounded at 4.0 s) or
    /// sweeping the unified `320 ms easeOutCubic` unblur (`0.0 -> 1.0`).
    Entering {
        /// Outgoing native screen dissolving behind CarPlay (`None` on Reverse-origin unblur).
        from: Option<Screen>,
        /// True across the `320 ms` obsidian lift from Boot Veil / Door-Open Pre-Wake / cold Reverse.
        from_boot_veil: bool,
        start_bg_vis: f32,
        wait_s: f32,
        unblur_elapsed_s: f32,
    },
    /// Settled crisp `Screen::CarPlay` (`cp_unblur = 1.0` whenever `carplay_video_ready`).
    SettledCarPlay,
    /// Symmetric `320 ms easeOutCubic` `CarPlay -> Greenlight` exit dissolve.
    Exiting { to: Screen, elapsed_s: f32 },
}

impl CarPlayTransition {
    /// Start a normal `Greenlight -> CarPlay` entry (preserving mid-flight reversal continuity).
    pub fn begin_enter(
        &mut self,
        from: Screen,
        from_boot_veil: bool,
        raw_bg_vis: f32,
        carplay_video_ready: bool,
        prev_cp_w: f32,
    ) -> f32 {
        let clamped_bg = if from_boot_veil {
            0.0
        } else {
            let v = raw_bg_vis.clamp(0.0, 1.0);
            if v < 0.005 {
                0.0
            } else if v > 0.995 {
                1.0
            } else {
                v
            }
        };
        let (unblur_elapsed_s, snap_cp_w) =
            if !from_boot_veil && carplay_video_ready && prev_cp_w > 0.01 && prev_cp_w < 0.99 {
                let inv_u = (1.0 - (1.0 - prev_cp_w).cbrt()).clamp(0.0, 1.0);
                (inv_u * CARPLAY_UNBLUR_SECS, prev_cp_w)
            } else {
                (0.0, 0.0)
            };
        *self = Self::Entering {
            from: Some(from),
            from_boot_veil,
            start_bg_vis: clamped_bg,
            wait_s: 0.0,
            unblur_elapsed_s,
        };
        snap_cp_w
    }

    /// Start an obsidian-lift CarPlay entry from Door-Open Stealth Pre-Wake or cold Reverse.
    #[inline]
    pub fn begin_enter_from_obsidian(&mut self, from: Screen) {
        *self = Self::Entering {
            from: Some(from),
            from_boot_veil: true,
            start_bg_vis: 0.0,
            wait_s: 0.0,
            unblur_elapsed_s: 0.0,
        };
    }

    /// Start a Reverse-origin CarPlay entry (no outgoing native plane behind CarPlay).
    #[inline]
    pub fn begin_enter_from_reverse(&mut self) {
        *self = Self::Entering {
            from: None,
            from_boot_veil: false,
            start_bg_vis: 0.0,
            wait_s: 0.0,
            unblur_elapsed_s: 0.0,
        };
    }

    /// Mark `Screen::CarPlay` fully settled (`cp_unblur = 1.0`).
    #[inline]
    pub fn settle_carplay(&mut self) {
        *self = Self::SettledCarPlay;
    }

    /// Start a symmetric `320 ms easeOutCubic` `CarPlay -> Greenlight` exit (or snap to `Idle`
    /// when `prev_cp_w <= 0.01`). Returns `true` if `springs.cp_w` should snap to `0.0`.
    pub fn begin_exit(&mut self, to: Screen, prev_cp_w: f32) -> bool {
        if prev_cp_w > 0.01 {
            let elapsed_s = if prev_cp_w < 0.99 {
                let exit_p = (1.0 - prev_cp_w).clamp(0.0, 1.0);
                let inv_u = (1.0 - (1.0 - exit_p).cbrt()).clamp(0.0, 1.0);
                inv_u * CARPLAY_EXIT_SECS
            } else {
                0.0
            };
            *self = Self::Exiting { to, elapsed_s };
            false
        } else {
            *self = Self::Idle;
            true
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        *self = Self::Idle;
    }

    /// Clear any active entry fields while keeping `Exiting` intact (used when navigating
    /// between non-CarPlay screens on the same screen).
    #[inline]
    pub fn clear_entry_only(&mut self) {
        if !matches!(*self, Self::Exiting { .. }) {
            *self = Self::Idle;
        }
    }

    /// Clear any active `Exiting` dissolve (used on Reverse preemption or non-CarPlay screen change).
    #[inline]
    pub fn clear_exit(&mut self) {
        if matches!(*self, Self::Exiting { .. }) {
            *self = Self::Idle;
        }
    }

    /// Reset unblur timer when video transitions `false -> true` while already on `Screen::CarPlay`.
    #[inline]
    pub fn reset_unblur_for_video_ready(&mut self) {
        match self {
            Self::Entering {
                unblur_elapsed_s, ..
            } => *unblur_elapsed_s = 0.0,
            Self::Idle | Self::SettledCarPlay | Self::Exiting { .. } => {
                *self = Self::Entering {
                    from: None,
                    from_boot_veil: false,
                    start_bg_vis: 0.0,
                    wait_s: 0.0,
                    unblur_elapsed_s: 0.0,
                };
            }
        }
    }

    /// Keep blur ready if video drops before an in-progress unblur completes.
    #[inline]
    pub fn reset_unblur_if_incomplete(&mut self) {
        if let Self::Entering {
            unblur_elapsed_s, ..
        } = self
            && *unblur_elapsed_s < CARPLAY_UNBLUR_SECS
        {
            *unblur_elapsed_s = 0.0;
        }
    }

    /// Clear `from_boot_veil` flag when Reverse interrupts an obsidian lift.
    #[inline]
    pub fn clear_boot_veil_flag(&mut self) {
        if let Self::Entering { from_boot_veil, .. } = self {
            *from_boot_veil = false;
        }
    }

    #[inline]
    pub const fn enter_from(self) -> Option<Screen> {
        match self {
            Self::Entering { from, .. } => from,
            Self::Idle | Self::SettledCarPlay | Self::Exiting { .. } => None,
        }
    }

    #[inline]
    pub const fn exit_to(self) -> Option<Screen> {
        match self {
            Self::Exiting { to, .. } => Some(to),
            Self::Idle | Self::Entering { .. } | Self::SettledCarPlay => None,
        }
    }

    #[inline]
    pub const fn from_boot_veil(self) -> bool {
        matches!(
            self,
            Self::Entering {
                from_boot_veil: true,
                ..
            }
        )
    }

    #[inline]
    pub const fn start_bg_vis(self) -> f32 {
        match self {
            Self::Entering { start_bg_vis, .. } => start_bg_vis,
            Self::Idle | Self::SettledCarPlay | Self::Exiting { .. } => 0.0,
        }
    }

    #[inline]
    pub const fn unblur_elapsed_s(self) -> f32 {
        match self {
            Self::Entering {
                unblur_elapsed_s, ..
            } => unblur_elapsed_s,
            Self::SettledCarPlay => CARPLAY_UNBLUR_SECS,
            Self::Idle | Self::Exiting { .. } => 0.0,
        }
    }

    #[inline]
    pub fn unblur_progress(self, carplay_video_ready: bool) -> f32 {
        if carplay_video_ready {
            ease_out_cubic(self.unblur_elapsed_s(), CARPLAY_UNBLUR_SECS)
        } else {
            0.0
        }
    }

    /// Advance CarPlay entry while `screen == Screen::CarPlay && reverse_exit == Idle`.
    /// Returns `Some(fallback_screen)` if the 4.0 s cold-IDR wait timed out.
    pub fn step_entry(
        &mut self,
        dt: f32,
        waiting_stage_a_boot_veil: bool,
        carplay_video_ready: bool,
    ) -> Option<Screen> {
        if matches!(*self, Self::Idle | Self::Exiting { .. }) {
            *self = Self::Entering {
                from: None,
                from_boot_veil: false,
                start_bg_vis: 0.0,
                wait_s: 0.0,
                unblur_elapsed_s: 0.0,
            };
        }
        match self {
            Self::Entering {
                from,
                from_boot_veil,
                wait_s,
                unblur_elapsed_s,
                ..
            } => {
                if waiting_stage_a_boot_veil {
                    *unblur_elapsed_s = 0.0;
                    *wait_s = 0.0;
                    None
                } else if carplay_video_ready {
                    *unblur_elapsed_s = (*unblur_elapsed_s + dt).min(CARPLAY_UNBLUR_SECS);
                    if *unblur_elapsed_s >= CARPLAY_UNBLUR_SECS {
                        *from_boot_veil = false;
                    }
                    None
                } else {
                    *unblur_elapsed_s = 0.0;
                    if let Some(from_screen) = *from {
                        *wait_s = (*wait_s + dt).min(CARPLAY_ENTER_HOLD_TIMEOUT_SECS + 1.0);
                        if *wait_s >= CARPLAY_ENTER_HOLD_TIMEOUT_SECS {
                            let dest = if from_screen == Screen::CarPlayStandby {
                                Screen::Home
                            } else {
                                from_screen
                            };
                            return Some(dest);
                        }
                    }
                    None
                }
            }
            Self::SettledCarPlay => {
                if waiting_stage_a_boot_veil || !carplay_video_ready {
                    *self = Self::Entering {
                        from: None,
                        from_boot_veil: false,
                        start_bg_vis: 0.0,
                        wait_s: 0.0,
                        unblur_elapsed_s: 0.0,
                    };
                }
                None
            }
            Self::Idle | Self::Exiting { .. } => None,
        }
    }

    /// Complete a finished `Entering` animation after frame weights have snapped to `1.0`.
    #[inline]
    pub fn finish_entry_if_done(&mut self, carplay_video_ready: bool) {
        if let Self::Entering {
            unblur_elapsed_s, ..
        } = *self
            && carplay_video_ready
            && unblur_elapsed_s >= CARPLAY_UNBLUR_SECS
        {
            *self = Self::SettledCarPlay;
        }
    }

    /// Advance a `CarPlay -> Greenlight` exit timeline by `dt`, returning `Some(exit_p)` while active.
    pub fn step_exit(&mut self, dt: f32, can_run: bool) -> Option<f32> {
        if can_run {
            if let Self::Exiting { elapsed_s, .. } = self {
                *elapsed_s = (*elapsed_s + dt).min(CARPLAY_EXIT_SECS);
                return Some(ease_out_cubic(*elapsed_s, CARPLAY_EXIT_SECS));
            }
            None
        } else {
            self.clear_exit();
            None
        }
    }

    /// Complete a finished `Exiting` animation after `cp_w` reaches `0.0`.
    #[inline]
    pub fn finish_exit_if_done(&mut self) -> bool {
        if let Self::Exiting { elapsed_s, .. } = *self
            && elapsed_s >= CARPLAY_EXIT_SECS
        {
            *self = Self::Idle;
            true
        } else {
            false
        }
    }
}

/// Exclusive wake / cold-boot reveal / ACC-off exhale / deep-sleep lifecycle state machine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SleepLifecycle {
    /// Cold-boot Frame-0 `#000000` hold waiting for Frame-0 VSYNC or early input (`awake = true`).
    ColdBootRevealArmed,
    /// Display is awake and either running the `520 ms` First Breath reveal or settled at `1.0`.
    Awake {
        reveal_elapsed_s: f32,
        step_clamps: u8,
        /// True when `WakeSleep { awake: false }` arrived during FMVSS 111 Reverse; sleeps on exit.
        pending_sleep_after_reverse: bool,
    },
    /// Running the deterministic `220 ms` ACC-OFF Horizon Exhale (`1.0 -> 0.0`).
    ExhalingToSleep { elapsed_s: f32, start_wake: f32 },
    /// Fully asleep (`wake == 0.0`, `RequestDeepSleep` already emitted or cold-booted dark).
    DeepSleep,
}

impl Default for SleepLifecycle {
    fn default() -> Self {
        Self::Awake {
            reveal_elapsed_s: 0.0,
            step_clamps: 0,
            pending_sleep_after_reverse: false,
        }
    }
}

impl SleepLifecycle {
    #[inline]
    pub const fn is_awake(self) -> bool {
        matches!(self, Self::ColdBootRevealArmed | Self::Awake { .. })
    }

    #[inline]
    pub const fn is_cold_boot_reveal_armed(self) -> bool {
        matches!(self, Self::ColdBootRevealArmed)
    }

    #[inline]
    pub const fn pending_sleep_after_reverse(self) -> bool {
        matches!(
            self,
            Self::Awake {
                pending_sleep_after_reverse: true,
                ..
            }
        )
    }

    #[inline]
    pub const fn wake_target(self) -> f32 {
        match self {
            Self::Awake { .. } => 1.0,
            Self::ColdBootRevealArmed | Self::ExhalingToSleep { .. } | Self::DeepSleep => 0.0,
        }
    }

    #[inline]
    pub fn arm_cold_boot_reveal(&mut self) {
        *self = Self::ColdBootRevealArmed;
    }

    #[inline]
    pub fn enter_cold_stealth_sleep(&mut self) {
        *self = Self::DeepSleep;
    }

    /// Release cold-boot reveal (snapping immediately to settled `1.0` when `in_reverse`).
    pub fn begin_cold_boot_reveal(&mut self, in_reverse: bool, current_wake_v: f32) {
        if in_reverse {
            *self = Self::Awake {
                reveal_elapsed_s: WAKE_REVEAL_SECS,
                step_clamps: 0,
                pending_sleep_after_reverse: false,
            };
            return;
        }
        let restart = matches!(*self, Self::ColdBootRevealArmed) || current_wake_v < 0.05;
        let reveal_elapsed_s = if restart {
            0.0
        } else if let Self::Awake {
            reveal_elapsed_s, ..
        } = *self
        {
            reveal_elapsed_s
        } else {
            0.0
        };
        *self = Self::Awake {
            reveal_elapsed_s,
            step_clamps: if restart { 48 } else { 0 },
            pending_sleep_after_reverse: false,
        };
    }

    /// Snap directly to settled `Awake` (`reveal_elapsed_s = WAKE_REVEAL_SECS`, `0` clamps).
    #[inline]
    pub fn snap_settled_awake(&mut self) {
        let pending_sleep = self.pending_sleep_after_reverse();
        *self = Self::Awake {
            reveal_elapsed_s: WAKE_REVEAL_SECS,
            step_clamps: 0,
            pending_sleep_after_reverse: pending_sleep,
        };
    }

    /// Record deferred sleep when `WakeSleep { awake: false }` arrives during FMVSS 111 Reverse.
    #[inline]
    pub fn defer_sleep_until_reverse_exit(&mut self) {
        let reveal_elapsed_s = match *self {
            Self::Awake {
                reveal_elapsed_s, ..
            } => reveal_elapsed_s,
            Self::ColdBootRevealArmed | Self::ExhalingToSleep { .. } | Self::DeepSleep => {
                WAKE_REVEAL_SECS
            }
        };
        *self = Self::Awake {
            reveal_elapsed_s,
            step_clamps: 0,
            pending_sleep_after_reverse: true,
        };
    }

    /// Consume and clear any deferred sleep latched during FMVSS 111 Reverse.
    #[inline]
    pub fn take_pending_sleep_after_reverse(&mut self) -> bool {
        if let Self::Awake {
            pending_sleep_after_reverse,
            ..
        } = self
            && *pending_sleep_after_reverse
        {
            *pending_sleep_after_reverse = false;
            true
        } else {
            false
        }
    }

    /// Transition to `Awake` (preserving partial reveal progress on mid-exhale reversal).
    pub fn wake_up(&mut self, current_wake_v: f32) -> bool {
        let was_awake = self.is_awake();
        let (reveal_elapsed_s, step_clamps) = if !was_awake {
            (
                current_wake_v.clamp(0.0, 1.0) * WAKE_REVEAL_SECS,
                if current_wake_v < 0.05 { 48 } else { 0 },
            )
        } else if let Self::Awake {
            reveal_elapsed_s, ..
        } = *self
        {
            (reveal_elapsed_s, 0)
        } else {
            (0.0, 0)
        };
        *self = Self::Awake {
            reveal_elapsed_s,
            step_clamps,
            pending_sleep_after_reverse: false,
        };
        was_awake
    }

    /// Transition to `ExhalingToSleep` (or preserve `DeepSleep` across redundant dark ticks).
    pub fn begin_sleep(&mut self, current_wake_v: f32) -> bool {
        let was_awake = self.is_awake();
        match *self {
            Self::DeepSleep => {}
            Self::ExhalingToSleep { start_wake, .. } if start_wake > 0.0 => {}
            Self::ColdBootRevealArmed | Self::Awake { .. } | Self::ExhalingToSleep { .. } => {
                *self = Self::ExhalingToSleep {
                    elapsed_s: 0.0,
                    start_wake: current_wake_v.clamp(0.0, 1.0),
                };
            }
        }
        was_awake
    }

    /// Compute the per-step `dt` ceiling (clamping early cold-boot reveal steps to `1/60 s`).
    pub fn step_max_dt(&mut self, current_wake_v: f32) -> f32 {
        if let Self::Awake { step_clamps, .. } = self {
            if *step_clamps > 0 && current_wake_v >= 0.995 {
                *step_clamps = 0;
            }
            if *step_clamps > 0 {
                *step_clamps -= 1;
                return 1.0 / 60.0;
            }
        }
        0.035
    }

    /// Advance the reveal or exhale curve by `dt`, returning `Some(snapped_wake)` when active.
    pub fn step_wake_curve(&mut self, dt: f32) -> Option<f32> {
        match self {
            Self::ColdBootRevealArmed => None,
            Self::Awake {
                reveal_elapsed_s, ..
            } => {
                *reveal_elapsed_s = (*reveal_elapsed_s + dt).min(WAKE_REVEAL_SECS);
                Some((*reveal_elapsed_s / WAKE_REVEAL_SECS).clamp(0.0, 1.0))
            }
            Self::ExhalingToSleep {
                elapsed_s,
                start_wake,
            } => {
                *elapsed_s = (*elapsed_s + dt).min(ACC_OFF_EXHALE_SECS);
                Some(acc_off_exhale_wake(*elapsed_s, *start_wake))
            }
            Self::DeepSleep => Some(0.0),
        }
    }

    /// Subtle `-3%` Z-recede during ACC-OFF exhale / deep sleep (`0.0` while awake or armed).
    #[inline]
    pub fn exhale_recede(self, current_wake_v: f32) -> f32 {
        match self {
            Self::ExhalingToSleep { .. } | Self::DeepSleep => {
                let wt = ((current_wake_v - 0.48) / 0.50).clamp(0.0, 1.0);
                1.0 - wt
            }
            Self::ColdBootRevealArmed | Self::Awake { .. } => 0.0,
        }
    }

    /// Emit `KodoAction::RequestDeepSleep` once when `ExhalingToSleep` finishes (`wake < 0.015`,
    /// never while hardware Reverse is engaged) and lock into [`Self::DeepSleep`].
    #[inline]
    pub fn take_deep_sleep_request(
        &mut self,
        hw_reverse_engaged: bool,
        current_wake_v: f32,
    ) -> bool {
        if matches!(*self, Self::ExhalingToSleep { .. })
            && !hw_reverse_engaged
            && current_wake_v < 0.015
        {
            *self = Self::DeepSleep;
            true
        } else {
            false
        }
    }
}
