//! Exclusive optical blur-to-black curtain state machine for manual / auto `SCREEN_OFF`.
//!
//! Kept strictly independent of ACC-off [`super::SleepLifecycle`] so manual or timed display
//! blanking never clears vehicle warnings, drops CarPlay audio, or triggers `RequestDeepSleep`.

use super::{SCREEN_OFF_CURTAIN_SECS, SCREEN_ON_CURTAIN_SECS, ease_out_cubic_01};

/// Exclusive optical curtain phase (`0.0` = fully visible, `1.0` = pure `#000000`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum ScreenCurtainState {
    #[default]
    Open,
    Closing {
        elapsed_s: f32,
        start_curtain: f32,
    },
    Closed,
    Opening {
        elapsed_s: f32,
        start_curtain: f32,
    },
}

impl ScreenCurtainState {
    /// Current optical curtain density (`0.0` = fully visible, `1.0` = pure `#000000`).
    #[inline]
    pub fn value(self) -> f32 {
        match self {
            Self::Open => 0.0,
            Self::Closed => 1.0,
            Self::Closing {
                elapsed_s,
                start_curtain,
            } => {
                let dur = Self::close_duration(start_curtain);
                let u = (elapsed_s / dur).clamp(0.0, 1.0);
                // Smooth cubic ease-in-out (`3u^2 - 2u^3`, matching `acc_off_exhale_wake`) so
                // Frame 1 (`16.7 ms / 340 ms`) crosses `0.001` immediately with zero 1-frame dead zone.
                let ease = u * u * (3.0 - 2.0 * u);
                (start_curtain + (1.0 - start_curtain) * ease).clamp(0.0, 1.0)
            }
            Self::Opening {
                elapsed_s,
                start_curtain,
            } => {
                let dur = Self::open_duration(start_curtain);
                let u = (elapsed_s / dur).clamp(0.0, 1.0);
                (start_curtain * (1.0 - ease_out_cubic_01(u))).clamp(0.0, 1.0)
            }
        }
    }

    /// Snap immediately without animation (used during cold-boot `SCREEN_OFF` initialization).
    #[inline]
    pub fn snap(&mut self, off: bool) {
        *self = if off { Self::Closed } else { Self::Open };
    }

    /// Begin a smooth blur-to-black close (`340 ms`) or emergence open (`300 ms`), preserving
    /// current visual progress cleanly on mid-flight reversals.
    pub fn set_off(&mut self, off: bool) {
        let cur = self.value();
        if off {
            if matches!(*self, Self::Closing { .. } | Self::Closed) {
                return;
            }
            if cur >= 0.999 {
                *self = Self::Closed;
            } else {
                *self = Self::Closing {
                    elapsed_s: 0.0,
                    start_curtain: cur,
                };
            }
        } else {
            if matches!(*self, Self::Opening { .. } | Self::Open) {
                return;
            }
            if cur <= 0.001 {
                *self = Self::Open;
            } else {
                *self = Self::Opening {
                    elapsed_s: 0.0,
                    start_curtain: cur,
                };
            }
        }
    }

    /// Advance the optical curtain timeline by `dt` seconds and return the updated density.
    pub fn step(&mut self, dt: f32) -> f32 {
        match self {
            Self::Open => 0.0,
            Self::Closed => 1.0,
            Self::Closing {
                elapsed_s,
                start_curtain,
            } => {
                let dur = Self::close_duration(*start_curtain);
                *elapsed_s = (*elapsed_s + dt).min(dur);
                if *elapsed_s >= dur {
                    *self = Self::Closed;
                    1.0
                } else {
                    self.value()
                }
            }
            Self::Opening {
                elapsed_s,
                start_curtain,
            } => {
                let dur = Self::open_duration(*start_curtain);
                *elapsed_s = (*elapsed_s + dt).min(dur);
                if *elapsed_s >= dur {
                    *self = Self::Open;
                    0.0
                } else {
                    self.value()
                }
            }
        }
    }

    #[inline]
    fn close_duration(start_curtain: f32) -> f32 {
        let rem = (1.0 - start_curtain).clamp(0.0, 1.0);
        (SCREEN_OFF_CURTAIN_SECS * rem).max(0.016)
    }

    #[inline]
    fn open_duration(start_curtain: f32) -> f32 {
        let rem = start_curtain.clamp(0.0, 1.0);
        (SCREEN_ON_CURTAIN_SECS * rem).max(0.016)
    }
}
