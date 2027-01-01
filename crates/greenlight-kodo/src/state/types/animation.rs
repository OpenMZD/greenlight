//! Animation timing constants, easing curves, 3D plane pose, and transition phase enums.

use super::super::pose::{pose_to_mvp_800x480, project_plane_point_800x480};

/// Smooth single-pass Reverse entry optical crossfade (`200 ms easeOutCubic`) once CVBS locks.
pub const REVERSE_ENTRY_TRANSITION_SECS: f32 = 0.200;
/// Smooth Reverse -> CarPlay optical defocus duration (`120 ms` cubic S-curve) while waiting for
/// iOS `unborrow:acc` -> first IDR (`HoldingCarPlay`), eliminating the 1-frame snap to blurred hold.
pub const REVERSE_EXIT_HOLD_BLUR_SECS: f32 = 0.120;
/// Single seamless Reverse -> CarPlay exit cross-dissolve (`240 ms easeOutCubic`, zero zoom-out).
pub const REVERSE_EXIT_CARPLAY_UNBLUR_SECS: f32 = 0.240;
/// Single seamless Reverse -> native (Home/Settings/FM/Maps) exit cross-dissolve (`240 ms easeOutCubic`, zero zoom-out).
pub const REVERSE_EXIT_NATIVE_DISSOLVE_SECS: f32 = 0.240;
/// Safety ceiling (`4.0 s`) for holding blurred Reverse while waiting for fresh CarPlay DMABUF.
pub const REVERSE_EXIT_HOLD_TIMEOUT_SECS: f32 = 4.0;
/// Unified Greenlight -> CarPlay rack-focus entry duration (`320 ms easeOutCubic`, `1.18x -> 1.00x`).
pub const CARPLAY_UNBLUR_SECS: f32 = 0.320;
/// Symmetric CarPlay -> Greenlight rack-focus exit duration (`320 ms easeOutCubic`, exact mirror of entry).
pub const CARPLAY_EXIT_SECS: f32 = 0.320;
/// Normalized unified entry progress at which the outgoing Greenlight plane finishes dissolving (`0.0 -> 0.55`).
pub const CARPLAY_ENTER_DISSOLVE_END: f32 = 0.55;
/// Safety fallback timeout (`4.0 s`) holding outgoing Greenlight screen crisp at `1.0` alpha while
/// waiting for explicit `FocusCarPlay` first IDR before cleanly aborting back to outgoing screen.
pub const CARPLAY_ENTER_HOLD_TIMEOUT_SECS: f32 = 4.0;
/// Cohesive 4-stage First Breath cold-boot & ACC-ON reveal duration (`520 ms`, per-stage `easeOutCubic`).
pub const WAKE_REVEAL_SECS: f32 = 0.520;
/// Sculpted Mazda Crest Boot Veil phone-absent fallback timeout (`8.0 s` after reveal).
pub const BOOT_VEIL_TIMEOUT_SECS: f32 = 8.0;
/// Bounded Boot Veil active BT -> Wi-Fi handoff grace ceiling (`13.0 s` hard cap while a paired
/// phone is actively negotiating CarPlay handoff so late wireless attaches land directly on
/// CarPlay without briefly flashing Home).
pub const BOOT_VEIL_ACTIVE_HANDOFF_TIMEOUT_SECS: f32 = 13.0;
/// Sculpted Mazda Crest Boot Veil exit dissolve duration (`140 ms` scale `1.00 -> 0.96`, alpha `1 -> 0`).
pub const BOOT_VEIL_EXIT_SECS: f32 = 0.140;
/// Sculpted Mazda Crest Boot Veil final recede scale on exit (`1.00 -> 0.96`).
pub const BOOT_VEIL_EXIT_SCALE_END: f32 = 0.96;
/// Sculpted Mazda Crest Boot Veil traveling point-light architectural sweep period (`7.2 s`).
pub const BOOT_VEIL_SWEEP_PERIOD_SECS: f32 = 7.2;
/// Sculpted Mazda Crest Boot Veil initial sweep phase (`u = 0.16`, grazing left rim on LCD reveal).
pub const BOOT_VEIL_SWEEP_START_U: f32 = 0.16;
/// Sculpted Mazda Crest Boot Veil gentle cold-boot point-light fade-in (`250 ms`).
pub const BOOT_VEIL_REVEAL_FADE_SECS: f32 = 0.250;
/// Maximum warm-up grace window (`1.5 s`) suppressing "Camera Signal Unavailable" while ADV7182 locks.
pub const REVERSE_WARMUP_TIMEOUT_SECS: f32 = 1.50;
/// Issue #58 ACC-OFF Horizon Exhale duration (`220 ms` cubic ease-in-out; fits `<= 250 ms` quiesce).
pub const ACC_OFF_EXHALE_SECS: f32 = 0.220;
/// Manual / auto Screen Off optical blur-to-black curtain duration (`340 ms` cubic ease-in-out,
/// finishing 40 ms ahead of `mzdd`'s `380 ms` off PWM cut).
pub const SCREEN_OFF_CURTAIN_SECS: f32 = 0.340;
/// Manual / auto Screen On optical emergence duration (`300 ms` cubic ease-out, phase-locked 1:1
/// with `mzdd`'s `300 ms` wake PWM ramp).
pub const SCREEN_ON_CURTAIN_SECS: f32 = 0.300;
/// Concept #7 Sculpted Right Crescent Volume HUD: Kodo Crescent Ignition duration (`280 ms`).
pub const VOL_ENTER_SECS: f32 = 0.280;
/// Concept #7 Sculpted Right Crescent Volume HUD: Kodo Eclipse Retract duration (`320 ms`).
pub const VOL_EXIT_SECS: f32 = 0.320;
/// Concept #7 Volume HUD hold duration while active/unmuted (`1.8 s`).
pub const VOL_HOLD_ACTIVE_SECS: f32 = 1.80;
/// Concept #7 Volume HUD hold duration while muted (`2.0 s`).
pub const VOL_HOLD_MUTED_SECS: f32 = 2.00;
/// Auto Pearl <-> Night hysteresis upper threshold (`Y >= 168` -> Daylight Pearl).
pub const VOL_PEARL_ON_LUMA: u8 = 168;
/// Auto Pearl <-> Night hysteresis lower threshold (`Y <= 132` -> Night Smoked).
pub const VOL_PEARL_OFF_LUMA: u8 = 132;
/// Volume HUD v2 Macro Right Crescent geometry (2.5x thicker & taller for 7" 133-PPI dash).
pub const VOL_ARC_CX: f32 = 1142.0;
pub const VOL_ARC_CY: f32 = 240.0;
pub const VOL_ARC_RADIUS: f32 = 404.0;
pub const VOL_ARC_HALF_ANGLE: f32 = 0.505;
pub const VOL_ARC_STROKE_W: f32 = crate::tokens::VOL_ARC_THICK;
pub const VOL_ICON_X: f32 = 674.0;
pub const VOL_ICON_Y: f32 = 240.0;
pub const VOL_ICON_SIZE: f32 = crate::tokens::VOL_ICON_SIZE;
/// Perceptual audio taper exponent (`v^0.68`, strictly monotonic `0 -> 0`, `1 -> 1`).
pub const VOL_PERCEPTUAL_TAPER_EXP: f32 = crate::tokens::VOL_TAPER_EXP;

pub const MAP_ZOOM_MIN: f32 = 11.0;
pub const MAP_ZOOM_MAX: f32 = 17.0;
pub const MAP_ZOOM_DEFAULT_DRIVING: f32 = 15.0;
pub const MAP_ZOOM_DEFAULT_OVERVIEW: f32 = 12.0;

/// Strictly monotonic perceptual audio taper (`0 -> 0`, `1 -> 1`, cruising `0.22 -> ~0.36`).
#[inline]
pub fn perceptual_volume_taper(linear_norm: f32) -> f32 {
    let u = linear_norm.clamp(0.0, 1.0);
    if u <= 0.0 {
        0.0
    } else {
        u.powf(VOL_PERCEPTUAL_TAPER_EXP)
    }
}

/// Exact inverse of [`perceptual_volume_taper`] for 1:1 direct touch drag along the macro crescent.
#[inline]
pub fn inverse_perceptual_volume_taper(vis_norm: f32) -> f32 {
    let u = vis_norm.clamp(0.0, 1.0);
    if u <= 0.0 {
        0.0
    } else {
        u.powf(1.0 / VOL_PERCEPTUAL_TAPER_EXP)
    }
}

/// Unit-range cubic ease-in (`t^3`) clamped to `0.0..=1.0`.
#[inline]
pub fn ease_in_cubic_01(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    u * u * u
}

/// Unit-range cubic ease-out (`1 - (1 - t)^3`) clamped to `0.0..=1.0`.
#[inline]
pub fn ease_out_cubic_01(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Unit-range quartic ease-out (`1 - (1 - t)^4`) clamped to `0.0..=1.0`.
#[inline]
pub fn ease_out_quart_01(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv * inv
}

/// Unit-range cubic ease-in-out clamped to `0.0..=1.0`.
#[inline]
pub fn ease_in_out_cubic_01(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    if u < 0.5 {
        4.0 * u * u * u
    } else {
        let f = -2.0 * u + 2.0;
        1.0 - 0.5 * f * f * f
    }
}

/// Cubic ease-out (`1 - (1 - t)^3`) for `elapsed_s / duration_s`.
#[inline]
pub fn ease_out_cubic(elapsed_s: f32, duration_s: f32) -> f32 {
    if duration_s <= 0.0 {
        return 1.0;
    }
    let t = (elapsed_s / duration_s).clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

/// Quartic ease-out (`1 - (1 - t)^4`) for silky rack-focus CarPlay un-blur.
#[inline]
pub fn ease_out_quart(elapsed_s: f32, duration_s: f32) -> f32 {
    if duration_s <= 0.0 {
        return 1.0;
    }
    let t = (elapsed_s / duration_s).clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv * inv
}

/// Cubic ease-out (`1 - (1 - t)^3`) curve over [`REVERSE_ENTRY_TRANSITION_SECS`] (200 ms).
#[inline]
pub fn reverse_fade_ease_out(elapsed_s: f32) -> f32 {
    ease_out_cubic(elapsed_s, REVERSE_ENTRY_TRANSITION_SECS)
}

/// Issue #58 ACC-OFF Horizon Exhale curve (`start_wake -> 0.0` cubic ease-in-out over 220 ms).
#[inline]
pub fn acc_off_exhale_wake(elapsed_s: f32, start_wake: f32) -> f32 {
    let t = (elapsed_s / ACC_OFF_EXHALE_SECS).clamp(0.0, 1.0);
    let ease = t * t * (3.0 - 2.0 * t);
    start_wake.clamp(0.0, 1.0) * (1.0 - ease)
}

/// Concept #7 Sculpted Right Crescent Volume HUD choreography phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VolHudPhase {
    #[default]
    Hidden,
    /// `280 ms` Kodo Crescent Ignition unfurling symmetrically from the live-volume anchor ember.
    Entering,
    /// Settled hold (`1.8 s` active / `2.0 s` muted / infinite while touch-dragging).
    Shown,
    /// `320 ms` Kodo Eclipse Retract folding symmetrically back into the live-volume anchor ember.
    Exiting,
}

/// Sculpted Low-Profile Mazda Crest Boot Veil lifecycle phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BootVeilPhase {
    /// Normal Greenlight Kodo UI / live CarPlay (Boot Veil inactive).
    #[default]
    Inactive,
    /// Pure `#000000` obsidian + traveling point-light Mazda Crest + bottom-right paired device
    /// whisper & spinner while cold-boot auto-connecting CarPlay (zero Home flash!).
    Active,
    /// `140 ms` pure-obsidian fade-out (`scale 1.00 -> 0.96`, `alpha 1.0 -> 0.0`, `opaque_mask = 1.0`,
    /// `0` CarPlay pixels drawn) cleanly masking any blank all-black first IDR before Stage B lifts
    /// live painted CarPlay out of `#000000` over `320 ms easeOutCubic`.
    ExitingToCarPlay,
    /// `140 ms` gentle dissolve (`scale 1.00 -> 0.96`, `alpha 1.0 -> 0.0`) straight into
    /// Greenlight Kodo Home (or FM/Maps on Music/Nav hard key).
    ExitingToHome,
}

/// Single-phase seamless Reverse exit choreography (0 stacked GL_BLEND passes, 0 scale zoom-out).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReverseExitPhase {
    #[default]
    Idle,
    /// Brief `120 ms` soft-defocus into a calm 1.00x Reverse blur hold while awaiting a fresh CarPlay IDR.
    HoldingCarPlay,
    /// Single seamless `240 ms easeOutCubic` cross-dissolve: Reverse (1.00x) -> crisp CarPlay (1.00x).
    UnblurringCarPlay,
    /// Single seamless `240 ms easeOutCubic` cross-dissolve: Reverse (1.00x) -> native destination.
    DissolvingToNative,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Pose3D {
    pub pos: [f32; 3],
    pub rot: [f32; 3],
}

impl Pose3D {
    pub fn to_mvp_800x480(&self) -> [f32; 16] {
        pose_to_mvp_800x480(self)
    }

    pub fn project_point_800x480(&self, u: f32, v: f32) -> Option<[f32; 2]> {
        project_plane_point_800x480(self, u, v)
    }
}
