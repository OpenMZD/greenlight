//! Typed one-shot Sculpted Mazda Crest Boot Veil state machine (`BootVeilState`).
//!
//! Replaces overlapping phase, consumed, pre-wake, timer, and touch-swallow booleans so
//! Boot Veil can never replay after consumption or stay wedged over live CarPlay.

use super::{
    BOOT_VEIL_ACTIVE_HANDOFF_TIMEOUT_SECS, BOOT_VEIL_EXIT_SCALE_END, BOOT_VEIL_EXIT_SECS,
    BOOT_VEIL_TIMEOUT_SECS, BootVeilPhase, ease_out_cubic,
};

/// Exclusive lifecycle state of the one-shot Sculpted Mazda Crest Boot Veil.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum BootVeilState {
    /// Fresh cold boot before any reveal, Reverse, CarPlay, or wake decision has occurred.
    #[default]
    Unarmed,
    /// Door-Open Stealth Pre-Wake: ready to activate with `elapsed_s = 0.0` at ACC-ON wake.
    ArmedForWake,
    /// Visible Sculpted Mazda Crest Boot Veil (`alpha = 1.0`, `scale = 1.0`).
    Active { elapsed_s: f32 },
    /// Stage A (`140 ms`): fading Mazda Crest cleanly to pure `#000000` obsidian ahead of CarPlay.
    ExitingToCarPlay { elapsed_s: f32, exit_elapsed_s: f32 },
    /// Smooth `140 ms` dissolve (`scale 1.00 -> 0.96`, `alpha 1.0 -> 0.0`) into Kodo Home.
    ExitingToHome {
        elapsed_s: f32,
        exit_elapsed_s: f32,
        swallow_touch: bool,
    },
    /// One-shot latch permanently consumed: Boot Veil can never activate or replay again this boot.
    Consumed { swallow_touch: bool },
}

impl BootVeilState {
    /// Public renderer/frame phase projection.
    #[inline]
    pub const fn phase(self) -> BootVeilPhase {
        match self {
            Self::Unarmed | Self::ArmedForWake | Self::Consumed { .. } => BootVeilPhase::Inactive,
            Self::Active { .. } => BootVeilPhase::Active,
            Self::ExitingToCarPlay { .. } => BootVeilPhase::ExitingToCarPlay,
            Self::ExitingToHome { .. } => BootVeilPhase::ExitingToHome,
        }
    }

    #[inline]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active { .. })
    }

    #[inline]
    pub const fn is_exiting_to_carplay(self) -> bool {
        matches!(self, Self::ExitingToCarPlay { .. })
    }

    #[inline]
    pub const fn is_armed_for_wake(self) -> bool {
        matches!(self, Self::ArmedForWake)
    }

    /// True once the one-shot Boot Veil latch has been consumed (activated, exited, or bypassed).
    #[inline]
    pub const fn is_consumed(self) -> bool {
        matches!(
            self,
            Self::Active { .. }
                | Self::ExitingToCarPlay { .. }
                | Self::ExitingToHome { .. }
                | Self::Consumed { .. }
        )
    }

    #[inline]
    pub const fn elapsed_s(self) -> f32 {
        match self {
            Self::Active { elapsed_s }
            | Self::ExitingToCarPlay { elapsed_s, .. }
            | Self::ExitingToHome { elapsed_s, .. } => elapsed_s,
            Self::Unarmed | Self::ArmedForWake | Self::Consumed { .. } => 0.0,
        }
    }

    /// Current `(alpha, scale)` for the Boot Veil render pass.
    #[inline]
    pub fn alpha_and_scale(self) -> (f32, f32) {
        match self {
            Self::Unarmed | Self::ArmedForWake | Self::Consumed { .. } => (0.0, 1.0),
            Self::Active { .. } => (1.0, 1.0),
            Self::ExitingToCarPlay { exit_elapsed_s, .. }
            | Self::ExitingToHome { exit_elapsed_s, .. } => {
                let p = ease_out_cubic(exit_elapsed_s, BOOT_VEIL_EXIT_SECS);
                (
                    (1.0 - p).clamp(0.0, 1.0),
                    1.0 - (1.0 - BOOT_VEIL_EXIT_SCALE_END) * p,
                )
            }
        }
    }

    /// Arm Door-Open Stealth Pre-Wake (strictly a no-op once consumed).
    #[inline]
    pub fn arm_for_wake(&mut self) {
        if matches!(*self, Self::Unarmed) {
            *self = Self::ArmedForWake;
        }
    }

    /// Disarm Door-Open Pre-Wake wait without consuming the one-shot latch.
    #[inline]
    pub fn disarm_wake_wait(&mut self) {
        if matches!(*self, Self::ArmedForWake) {
            *self = Self::Unarmed;
        }
    }

    /// Activate Boot Veil immediately (`elapsed_s = 0.0`). Returns `false` if already consumed.
    #[inline]
    pub fn activate(&mut self) -> bool {
        match *self {
            Self::Unarmed | Self::ArmedForWake => {
                *self = Self::Active { elapsed_s: 0.0 };
                true
            }
            Self::Active { .. }
            | Self::ExitingToCarPlay { .. }
            | Self::ExitingToHome { .. }
            | Self::Consumed { .. } => false,
        }
    }

    /// Consume the one-shot latch without disturbing an already-active or exiting Boot Veil.
    #[inline]
    pub fn consume(&mut self) {
        if matches!(*self, Self::Unarmed | Self::ArmedForWake) {
            *self = Self::Consumed {
                swallow_touch: false,
            };
        }
    }

    /// Transition `Active -> ExitingToCarPlay` (returning `true`), or consume immediately (returning `false`).
    #[inline]
    pub fn begin_exit_to_carplay(&mut self) -> bool {
        match *self {
            Self::Active { elapsed_s } => {
                *self = Self::ExitingToCarPlay {
                    elapsed_s,
                    exit_elapsed_s: 0.0,
                };
                true
            }
            Self::Unarmed
            | Self::ArmedForWake
            | Self::ExitingToCarPlay { .. }
            | Self::ExitingToHome { .. }
            | Self::Consumed { .. } => {
                *self = Self::Consumed {
                    swallow_touch: false,
                };
                false
            }
        }
    }

    /// Transition `Active -> ExitingToHome` (returning `true`), or consume `Unarmed`/`ArmedForWake`.
    #[inline]
    pub fn begin_exit_to_home(&mut self, swallow_touch: bool) -> bool {
        match *self {
            Self::Active { elapsed_s } => {
                *self = Self::ExitingToHome {
                    elapsed_s,
                    exit_elapsed_s: 0.0,
                    swallow_touch,
                };
                true
            }
            Self::Unarmed | Self::ArmedForWake => {
                *self = Self::Consumed {
                    swallow_touch: false,
                };
                false
            }
            Self::ExitingToCarPlay { .. } | Self::ExitingToHome { .. } | Self::Consumed { .. } => {
                false
            }
        }
    }

    /// Immediately clear any active/exiting Boot Veil and permanently consume the one-shot latch.
    #[inline]
    pub fn cancel_immediate(&mut self) {
        *self = Self::Consumed {
            swallow_touch: false,
        };
    }

    /// Pause `Active` across transient FMVSS 111 Reverse; clear and consume every other variant.
    #[inline]
    pub fn on_enter_reverse(&mut self) {
        match *self {
            Self::Active { .. } => {}
            Self::Unarmed
            | Self::ArmedForWake
            | Self::ExitingToCarPlay { .. }
            | Self::ExitingToHome { .. }
            | Self::Consumed { .. } => {
                *self = Self::Consumed {
                    swallow_touch: false,
                };
            }
        }
    }

    /// Effective Boot Veil fallback timeout (`13.0 s` while a paired phone is actively negotiating
    /// BT -> Wi-Fi CarPlay handoff, `8.0 s` otherwise so phone-absent cold boots never wait longer).
    #[inline]
    pub const fn effective_timeout_s(active_handoff: bool) -> f32 {
        if active_handoff {
            BOOT_VEIL_ACTIVE_HANDOFF_TIMEOUT_SECS
        } else {
            BOOT_VEIL_TIMEOUT_SECS
        }
    }

    /// True if `Active` is still within its effective timeout (`8.0 s` phone-absent, `13.0 s`
    /// during active BT -> Wi-Fi handoff) and `eligible` holds on Reverse exit.
    #[inline]
    pub fn should_keep_on_reverse_exit(&self, eligible: bool, active_handoff: bool) -> bool {
        let timeout_s = Self::effective_timeout_s(active_handoff);
        matches!(*self, Self::Active { elapsed_s } if eligible && elapsed_s < timeout_s)
    }

    /// Advance active/exiting timers by `dt`. Returns `true` when `Active` reaches its effective
    /// timeout (`8.0 s` phone-absent, `13.0 s` active BT -> Wi-Fi handoff) and transitions to
    /// `ExitingToHome` (caller snaps `wake = 1.0`).
    pub fn step(
        &mut self,
        dt: f32,
        active_timer_running: bool,
        allow_timeout_dismiss: bool,
        active_handoff: bool,
    ) -> bool {
        match *self {
            Self::Unarmed | Self::ArmedForWake | Self::Consumed { .. } => false,
            Self::Active { ref mut elapsed_s } => {
                if !active_timer_running {
                    return false;
                }
                *elapsed_s += dt;
                let timeout_s = Self::effective_timeout_s(active_handoff);
                if *elapsed_s >= timeout_s && allow_timeout_dismiss {
                    let cur = *elapsed_s;
                    *self = Self::ExitingToHome {
                        elapsed_s: cur,
                        exit_elapsed_s: 0.0,
                        swallow_touch: false,
                    };
                    return true;
                }
                false
            }
            Self::ExitingToCarPlay {
                ref mut elapsed_s,
                ref mut exit_elapsed_s,
            } => {
                *elapsed_s += dt;
                *exit_elapsed_s = (*exit_elapsed_s + dt).min(BOOT_VEIL_EXIT_SECS);
                if *exit_elapsed_s >= BOOT_VEIL_EXIT_SECS {
                    *self = Self::Consumed {
                        swallow_touch: false,
                    };
                }
                false
            }
            Self::ExitingToHome {
                ref mut elapsed_s,
                ref mut exit_elapsed_s,
                swallow_touch,
            } => {
                *elapsed_s += dt;
                *exit_elapsed_s = (*exit_elapsed_s + dt).min(BOOT_VEIL_EXIT_SECS);
                if *exit_elapsed_s >= BOOT_VEIL_EXIT_SECS {
                    *self = Self::Consumed { swallow_touch };
                }
                false
            }
        }
    }

    /// True while trailing `Move`/`Up` events from a Boot Veil dismiss tap must be swallowed.
    #[inline]
    pub const fn should_swallow_touch(self) -> bool {
        matches!(
            self,
            Self::ExitingToHome {
                swallow_touch: true,
                ..
            } | Self::Consumed {
                swallow_touch: true
            }
        )
    }

    /// Clear the dismiss-tap touch swallow latch once the finger lifts or cancels.
    #[inline]
    pub fn clear_swallow_touch(&mut self) {
        match self {
            Self::ExitingToHome { swallow_touch, .. } | Self::Consumed { swallow_touch } => {
                *swallow_touch = false;
            }
            Self::Unarmed
            | Self::ArmedForWake
            | Self::Active { .. }
            | Self::ExitingToCarPlay { .. } => {}
        }
    }
}
