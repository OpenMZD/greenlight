// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-allocation Settings subpage hierarchical Push/Pop motion ("Horizon Depth Step").
//!
//! Coordinates the `240 ms easeOutCubic` directional pane glide (`SettingsSubTransition`)
//! alongside `KodoSprings::subpage_w` so every in-Settings drill-in (`Wi-Fi & Updates`,
//! `CarPlay Wi-Fi`, `Internet Wi-Fi Setup`, `Developer Options`, OEM `Vehicle` groups)
//! unfolds and returns as one cohesive glass sheet with zero new shaders and zero VBO growth.

use super::super::nav::NavRoute;
use super::super::springs::smoothstep;
use super::super::{KodoEngine, Screen, ease_out_cubic_01};

/// Duration (`240 ms`) of the in-Settings subpage Push/Pop depth glide.
pub const SETTINGS_SUB_TRANSITION_SECS: f32 = 0.24;

/// Zero-allocation `Copy` directional depth-glide timer for hierarchical Settings subpages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettingsSubTransition {
    /// `+1` Push deeper, `-1` Pop back, `0` settled.
    pub dir: i8,
    /// Elapsed transition time in seconds (`0.0..=SETTINGS_SUB_TRANSITION_SECS`).
    pub elapsed_s: f32,
    /// `true` for subpage-to-subpage transitions (`SettingsWifi <-> SettingsCarPlayWifi` or
    /// `SettingsWifi <-> SettingsDevWifiQr`); `false` for root-to-subpage transitions.
    pub same_level: bool,
    /// Outgoing subpage route latched across subpage-to-root Pop so `< Title` dissolves out
    /// smoothly with `subpage_w` instead of vanishing on Frame 0.
    pub exiting_route: Option<NavRoute>,
}

impl Default for SettingsSubTransition {
    fn default() -> Self {
        Self::settled()
    }
}

impl SettingsSubTransition {
    /// Idle / settled transition state (`dir = 0`, zero pose offset, `1.0` alpha).
    #[inline]
    pub const fn settled() -> Self {
        Self {
            dir: 0,
            elapsed_s: SETTINGS_SUB_TRANSITION_SECS,
            same_level: false,
            exiting_route: None,
        }
    }

    /// Start (or restart mid-flight) a Push (`dir = +1`) or Pop (`dir = -1`) transition.
    #[inline]
    pub fn start(&mut self, dir: i8, same_level: bool, exiting_route: Option<NavRoute>) {
        self.dir = dir.signum();
        self.elapsed_s = 0.0;
        self.same_level = same_level;
        self.exiting_route = exiting_route;
    }

    /// Immediately settle to neutral (`dir = 0`, no outgoing title latch).
    #[inline]
    pub fn settle(&mut self) {
        *self = Self::settled();
    }

    /// Advance the active glide timer by `dt` seconds.
    #[inline]
    pub fn step(&mut self, dt: f32) {
        if self.dir == 0 {
            return;
        }
        self.elapsed_s = (self.elapsed_s + dt.max(0.0)).min(SETTINGS_SUB_TRANSITION_SECS);
        if self.elapsed_s >= SETTINGS_SUB_TRANSITION_SECS {
            self.dir = 0;
            self.same_level = false;
        }
    }

    /// Normalized linear progress `u` in `0.0..=1.0` (`1.0` when settled).
    #[inline]
    pub fn progress_u(self) -> f32 {
        if self.dir == 0 {
            1.0
        } else {
            (self.elapsed_s / SETTINGS_SUB_TRANSITION_SECS).clamp(0.0, 1.0)
        }
    }

    /// Additive `(tx, tz, rx)` pose offsets applied to `pose_set_pane` around its `y = 126` hinge.
    #[inline]
    pub fn pane_pose_delta(self) -> (f32, f32, f32) {
        if self.dir == 0 {
            return (0.0, 0.0, 0.0);
        }
        let e = ease_out_cubic_01(self.progress_u());
        let rem = 1.0 - e;
        if self.dir > 0 {
            (36.0 * rem, -88.0 * rem, 0.09 * rem)
        } else {
            (-28.0 * rem, 54.0 * rem, -0.06 * rem)
        }
    }

    /// Cohesive alpha multiplier applied to Plane 6b (`rows`, hairlines, focus beam, scroll
    /// filament, QR stage, and contextual footer whisper).
    #[inline]
    pub fn pane_alpha_mul(self) -> f32 {
        settings_sub_pane_alpha_mul(self.dir, self.progress_u())
    }
}

/// Pure alpha multiplier helper shared between `SettingsSubTransition` and `KodoFrameState`.
#[inline]
pub fn settings_sub_pane_alpha_mul(dir: i8, u: f32) -> f32 {
    if dir == 0 {
        return 1.0;
    }
    let e = ease_out_cubic_01(u.clamp(0.0, 1.0));
    if dir > 0 {
        smoothstep(0.35, 0.84, e)
    } else {
        smoothstep(0.0, 0.62, e)
    }
}

impl KodoEngine {
    /// Start an animated Horizon Depth Step transition when visibly inside `Screen::Settings`
    /// (`set_w > 0.5`); otherwise settle cleanly to the destination state without stray motion.
    pub(crate) fn begin_settings_sub_transition(
        &mut self,
        dir: i8,
        same_level: bool,
        exiting_route: Option<NavRoute>,
    ) {
        if self.screen == Screen::Settings && self.springs.set_w.v > 0.5 && dir != 0 {
            self.set_sub.start(dir, same_level, exiting_route);
        } else {
            self.settle_settings_sub_transition();
        }
    }

    /// Immediately settle `SettingsSubTransition` (`dir = 0`) and snap `subpage_w` to its
    /// destination target (`1.0` in a subpage, `0.0` at root Settings) for 0 ms FMVSS 111 Reverse,
    /// cross-screen departures, category jumps, and cold stealth sleep.
    pub(crate) fn settle_settings_sub_transition(&mut self) {
        self.set_sub.settle();
        let target = if self.is_settings_subpage() { 1.0 } else { 0.0 };
        self.springs.subpage_w.snap(target);
    }

    /// Advance `SettingsSubTransition` on `Screen::Settings` and clear any completed outgoing title
    /// latch once `subpage_w` finishes exhaling to root.
    pub(crate) fn step_settings_sub_transition(&mut self, dt: f32, is_rev: bool) {
        if is_rev || self.screen != Screen::Settings {
            self.settle_settings_sub_transition();
            return;
        }
        self.set_sub.step(dt);
        if !self.is_settings_subpage() && self.springs.subpage_w.v <= 0.02 {
            self.set_sub.exiting_route = None;
        }
    }
}
