//! Shared Kodo Obsidian Layout Geometry & Touch `HitRect` Single Source of Truth (`800×480`).
//!
//! Consumes [`crate::tokens`] so visual draw anchors (`renderer/*`), spring targets
//! (`state/step*`, `state/lifecycle*`), and direct-manipulation touch hit-rects
//! (`state/touch*`) derive from ONE canonical definition and can never silently drift.
//!
//! Zero heap allocations, zero GL dependencies, `const`-evaluable wherever possible.

mod screens;
#[cfg(test)]
mod tests;
mod vehicle;

pub use screens::*;
pub use vehicle::*;

use crate::tokens::{DEVICE_DOT_PITCH, DEVICE_DOT_Y, SCREEN_CENTER_X, TOP_BAR_Y};
use crate::{SCREEN_H, SCREEN_W};

/// Logical LVDS viewport dimensions (`800.0 × 480.0`).
pub const SCREEN_W_F: f32 = SCREEN_W as f32;
pub const SCREEN_H_F: f32 = SCREEN_H as f32;
/// Automotive touch target minimum edge (`48.0 px` ≈ `9.2 mm` on 7" 133-PPI Mazda LVDS glass),
/// enforcing the same permanent ergonomic floor for touch targets as `FONT_FLOOR` in `tokens.rs`.
pub const TOUCH_TARGET_MIN: f32 = 48.0;

/// Axis-aligned logical-pixel rectangle (`800×480`, top-left origin) shared by renderer
/// quads/scissors and touch hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl HitRect {
    /// Construct a `HitRect` from explicit `(x0, y0, x1, y1)` bounds.
    #[inline]
    pub const fn from_bounds(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    /// Construct a `HitRect` centered at `(cx, cy)` with width `w` and height `h`.
    #[inline]
    pub const fn from_center(cx: f32, cy: f32, w: f32, h: f32) -> Self {
        Self {
            x0: cx - w * 0.5,
            y0: cy - h * 0.5,
            x1: cx + w * 0.5,
            y1: cy + h * 0.5,
        }
    }

    /// Inclusive containment (`x0..=x1`, `y0..=y1`).
    #[inline]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    /// Half-open containment (`x0..x1`, `y0..y1`) for adjacent non-overlapping bands/tabs.
    #[inline]
    pub fn contains_half_open(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }

    /// Inclusive on X (`x0..=x1`), half-open on Y (`y0..y1`).
    #[inline]
    pub fn contains_x_incl_y_excl(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y < self.y1
    }

    /// Geometric center `(cx, cy)`.
    #[inline]
    pub const fn center(&self) -> (f32, f32) {
        ((self.x0 + self.x1) * 0.5, (self.y0 + self.y1) * 0.5)
    }

    /// Width in logical pixels.
    #[inline]
    pub const fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    /// Height in logical pixels.
    #[inline]
    pub const fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    /// Expand this `HitRect` to a 4-vertex `GL_TRIANGLE_STRIP` `[x0,y0, x1,y0, x0,y1, x1,y1]`.
    #[inline]
    pub const fn to_strip_verts(&self) -> [f32; 8] {
        [
            self.x0, self.y0, self.x1, self.y0, self.x0, self.y1, self.x1, self.y1,
        ]
    }

    /// Returns `true` when the rectangle is non-degenerate and stays strictly inside `800×480`.
    #[inline]
    pub const fn within_viewport(&self) -> bool {
        self.x0 >= 0.0
            && self.y0 >= 0.0
            && self.x1 <= SCREEN_W_F
            && self.y1 <= SCREEN_H_F
            && self.x1 > self.x0
            && self.y1 > self.y0
    }
}

// ---------------------------------------------------------------------------
// 1. Unified Top Bar (`overlays/`, `geometry/`, `state/touch/`)
// ---------------------------------------------------------------------------

/// Top-left `<` back chevron visual center `(30, TOP_BAR_Y)` (tip `24.5 px` from left edge,
/// mirroring `TOP_BAR_RIGHT_X` `24 px` right margin).
pub const BACK_CHEVRON_X: f32 = 30.0;
pub const BACK_CHEVRON_Y: f32 = TOP_BAR_Y;
/// Standard sub-screen top-left Back hit-rect (`Settings`, `CarPlayStandby`).
pub const HIT_TOP_BACK: HitRect = HitRect::from_bounds(0.0, 0.0, 72.0, 64.0);
/// Extended flush-left `< <Group Name>` top-bar Back hit-rect inside a `SettingsGroup` sub-page
/// (`x = 0..324, y = 0..64`, strictly clear of `HIT_MID_CALL_TIMER` `330..470`).
pub const HIT_TOP_BACK_GROUP_TITLE: HitRect = HitRect::from_bounds(0.0, 0.0, 324.0, 64.0);
/// Slightly taller Maps top-left Back hit-rect (`68 px` tall).
pub const HIT_TOP_BACK_MAPS: HitRect = HitRect::from_bounds(0.0, 0.0, 72.0, 68.0);
/// FM/USB top-left Back hit-rect (abuts [`HIT_FM_TAB`] cleanly at `x = 64`).
pub const HIT_TOP_BACK_FM: HitRect = HitRect::from_bounds(0.0, 0.0, 64.0, 64.0);

/// Single source of truth for the top-left `<` back chevron hit target on every screen that displays one.
///
/// Screens without a top-left `<` chevron (`Home`, `CarPlay`, `Reverse`) return `None`.
#[inline]
pub const fn top_back_hit_rect(screen: crate::state::Screen) -> Option<HitRect> {
    match screen {
        crate::state::Screen::Fm => Some(HIT_TOP_BACK_FM),
        crate::state::Screen::Maps => Some(HIT_TOP_BACK_MAPS),
        crate::state::Screen::Vehicle
        | crate::state::Screen::Settings
        | crate::state::Screen::CarPlayStandby => Some(HIT_TOP_BACK),
        crate::state::Screen::Home
        | crate::state::Screen::CarPlay
        | crate::state::Screen::Reverse => None,
    }
}

/// Home top-left live CarPlay indicator dot & Wi-Fi glyph X centers (at `y = TOP_BAR_Y`;
/// dot outer edge `24.5 px` from left edge, mirroring `TOP_BAR_RIGHT_X` `24 px` right margin).
pub const HOME_STATUS_DOT_X: f32 = 30.0;
pub const HOME_WIFI_X: f32 = 58.0;
/// Home top-left live CarPlay quick-return hit-rect.
pub const HIT_HOME_CARPLAY_STATUS: HitRect = HitRect::from_bounds(0.0, 0.0, 104.0, 64.0);

/// Mid-call top-center emerald timer hit-rect (`140×64` centered on `SCREEN_CENTER_X`).
pub const HIT_MID_CALL_TIMER: HitRect =
    HitRect::from_bounds(SCREEN_CENTER_X - 70.0, 0.0, SCREEN_CENTER_X + 70.0, 64.0);

/// Sub-screen (`Settings`, `FM/USB`, `Vehicle`) top-right CarPlay dot + Wi-Fi quick-return hit-rect.
pub const HIT_SUB_CARPLAY_STATUS: HitRect = HitRect::from_bounds(644.0, 0.0, 720.0, 64.0);
/// Maps top-right CarPlay dot + Wi-Fi quick-return hit-rect.
pub const HIT_MAPS_CARPLAY_STATUS: HitRect = HitRect::from_bounds(644.0, 0.0, 722.0, 68.0);
/// Default clock-present top-right Wi-Fi anchor cap (`x <= 694`, dot at `wifi_x - 26`).
pub const SUB_WIFI_MAX_X: f32 = 694.0;
pub const SUB_STATUS_DOT_OFFSET_X: f32 = 26.0;

/// FM / USB top-bar source-switch text left anchors (at `y = TOP_BAR_Y`) & hit-rects.
pub const FM_TAB_TEXT_X: f32 = 74.0;
pub const USB_TAB_TEXT_X: f32 = 138.0;
pub const HIT_FM_TAB: HitRect = HitRect::from_bounds(64.0, 0.0, 122.0, 64.0);
pub const HIT_USB_TAB: HitRect = HitRect::from_bounds(122.0, 0.0, 196.0, 64.0);

// ---------------------------------------------------------------------------
// 2. Home Horizon, Liquid-Mercury Beads & Spatial Device / Pairing Horizon
// ---------------------------------------------------------------------------

/// Tight `206×52` logical quad for the 5-bead liquid-mercury Home indicator.
pub const HOME_MERCURY_QUAD: HitRect = HitRect::from_bounds(297.0, 404.0, 503.0, 456.0);
/// First liquid-mercury bead X center, inter-bead pitch, and baseline Y (5 stops centered at `400.0`).
pub const HOME_BEAD_START_X: f32 = 328.0;
pub const HOME_BEAD_PITCH: f32 = 36.0;
pub const HOME_BEAD_Y: f32 = 430.0;
/// Touch hit-rect over the 5-bead liquid-mercury indicator.
pub const HIT_HOME_BEADS: HitRect = HitRect::from_bounds(297.0, 400.0, 503.0, 458.0);

/// Horizontal X center of Home liquid-mercury bead `idx` (`0..5`).
#[inline]
pub fn home_bead_x(idx: usize) -> f32 {
    HOME_BEAD_START_X + (idx as f32) * HOME_BEAD_PITCH
}

/// Map a touch `x` inside [`HIT_HOME_BEADS`] to the nearest Home stop index `0..count`.
#[inline]
pub fn home_bead_index_at_x(x: f32, count: usize) -> usize {
    let max_b = count.saturating_sub(1) as i32;
    (((x - HOME_BEAD_START_X) / HOME_BEAD_PITCH).round() as i32).clamp(0, max_b) as usize
}

/// Home screen flanking tap thresholds (`x < 250` rotates left, `x > 550` rotates right).
pub const HOME_TAP_LEFT_MAX_X: f32 = 250.0;
pub const HOME_TAP_RIGHT_MIN_X: f32 = 550.0;

/// Stop 0 below-horizon phone/chevron Down-Bump touch hit-rect (`220..=580`, `295..=405`).
pub const HIT_HOME_DOWN_BUMP: HitRect = HitRect::from_bounds(220.0, 295.0, 580.0, 405.0);
/// Stop 0 downward chevron Y center (base position before bob/lift).
pub const HOME_DOWN_CHEVRON_Y: f32 = 386.0;

/// Top-center `"⌃ CarPlay"` breadcrumb lift-back hit-rect in Device / Pairing Horizon.
pub const HIT_HORIZON_BREADCRUMB: HitRect = HitRect::from_bounds(280.0, 0.0, 520.0, 78.0);
/// Spatial Device Horizon breadcrumb label & upward chevron Y coordinates.
pub const HORIZON_BREADCRUMB_Y: f32 = 38.0;
pub const HORIZON_BREADCRUMB_CHEVRON_Y: f32 = 18.0;

/// In-place bloomed Pairing Horizon bottom CTA (`Stop` / `Pair Again`, `y = 420..424`) hit-rect.
pub const HIT_PAIRING_HORIZON_CTA: HitRect =
    HitRect::from_bounds(0.0, 365.0, SCREEN_W_F, SCREEN_H_F);
/// Pairing bottom CTA baseline Y coordinates (`Stop` at 420, `Pair Again` at 424).
pub const PAIRING_CTA_STOP_Y: f32 = 420.0;
pub const PAIRING_CTA_RETRY_Y: f32 = 424.0;

/// Spatial Device Horizon pagination capsule dot band (`y = 406..=462`, centered on `DEVICE_DOT_Y`).
pub const HIT_DEVICE_DOTS_BAND: HitRect =
    HitRect::from_bounds(0.0, DEVICE_DOT_Y - 28.0, SCREEN_W_F, DEVICE_DOT_Y + 28.0);
/// Horizontal center of pagination capsule dot `idx` out of `total_stops` centered at `SCREEN_CENTER_X`.
#[inline]
pub fn device_dot_x(idx: usize, total_stops: usize) -> f32 {
    let sx = SCREEN_CENTER_X - ((total_stops.saturating_sub(1)) as f32 * DEVICE_DOT_PITCH) * 0.5;
    sx + (idx as f32) * DEVICE_DOT_PITCH
}

/// Hit-test a tap `(x, y)` against the Spatial Device Horizon pagination capsule dots.
#[inline]
pub fn device_dot_index_at(x: f32, y: f32, total_stops: usize) -> Option<usize> {
    if total_stops == 0 || !HIT_DEVICE_DOTS_BAND.contains(x, y) {
        return None;
    }
    let half_span = ((total_stops.saturating_sub(1)) as f32 * DEVICE_DOT_PITCH) * 0.5 + 24.0;
    if (x - SCREEN_CENTER_X).abs() > half_span {
        return None;
    }
    let sx = device_dot_x(0, total_stops);
    let idx = (((x - sx) / DEVICE_DOT_PITCH).round() as i32)
        .clamp(0, total_stops.saturating_sub(1) as i32) as usize;
    Some(idx)
}

/// Spatial Device Horizon flanking/center tap thresholds.
pub const DEV_HORIZON_LEFT_MAX_X: f32 = 245.0;
pub const DEV_HORIZON_RIGHT_MIN_X: f32 = 555.0;
pub const HIT_DEV_HORIZON_CENTER: HitRect = HitRect::from_bounds(
    DEV_HORIZON_LEFT_MAX_X,
    105.0,
    DEV_HORIZON_RIGHT_MIN_X,
    406.0,
);

// ---------------------------------------------------------------------------
// 3. Settings Horizon Ridge, Valley Rows, Sliders & Inline Phone Actions
// ---------------------------------------------------------------------------

/// Settings Valley row vertical layout (`4` visible rows starting at `y = 184`, pitch `70 px`).
pub const SET_ROW_TOP: f32 = 184.0;
pub const SET_ROW_PITCH: f32 = 70.0;
pub const SET_VISIBLE_ROWS: usize = 4;
/// Top boundary of the scrollable Settings Valley pane (`y >= 142`).
pub const SETTINGS_PANE_TOP_Y: f32 = 142.0;

/// Grouped `Settings -> Vehicle` root vertical layout (`5` OEM groups visible with zero scroll).
pub const SET_VEHICLE_GROUPS_ROW_TOP: f32 = 172.0;
pub const SET_VEHICLE_GROUPS_ROW_PITCH: f32 = 60.0;
pub const SET_VEHICLE_GROUPS_VISIBLE_ROWS: usize = 5;

/// Drilled-in `NavRoute::SettingsGroup` sub-page vertical layout (no Horizon Ridge rail;
/// `5` full-pitch `70 px` rows visible directly below the `< <Group Name>` top bar).
pub const SET_GROUP_ROW_TOP: f32 = 114.0;
pub const SET_GROUP_VISIBLE_ROWS: usize = 5;
pub const SET_GROUP_PANE_TOP_Y: f32 = 64.0;

/// Single source of truth for vertical Settings row metrics shared identically by
/// `renderer/settings/`, `state/touch/`, `state/controls/`, `state/step/`,
/// `state/frame_sync.rs`, and `state/settings/`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettingsListLayout {
    pub row_top: f32,
    pub row_pitch: f32,
    pub visible_rows: usize,
    pub pane_top_y: f32,
    pub scroll_track_top: f32,
    pub scroll_track_bot: f32,
    pub focus_beam_dy: f32,
    pub feather_top0: f32,
    pub feather_top1: f32,
    pub feather_bot0: f32,
    pub feather_bot_mid: f32,
    pub feather_bot_end: f32,
}

impl SettingsListLayout {
    /// Optical feather uniform parameters `[top0, top1, bot0, bot_mid, bot_end]` matching
    /// `uFeather` / `uFeatherBot` in `shaders.rs`.
    #[inline]
    pub const fn feather(&self) -> [f32; 5] {
        [
            self.feather_top0,
            self.feather_top1,
            self.feather_bot0,
            self.feather_bot_mid,
            self.feather_bot_end,
        ]
    }
}

/// Standard Settings tab layout (`Audio`, `Display`, `Phones`, `System`, single-group `Vehicle`).
pub const SETTINGS_LIST_STANDARD: SettingsListLayout = SettingsListLayout {
    row_top: SET_ROW_TOP,
    row_pitch: SET_ROW_PITCH,
    visible_rows: SET_VISIBLE_ROWS,
    pane_top_y: SETTINGS_PANE_TOP_Y,
    scroll_track_top: 166.0,
    scroll_track_bot: 414.0,
    focus_beam_dy: 30.0,
    feather_top0: 130.0,
    feather_top1: 161.0,
    feather_bot0: 424.0,
    feather_bot_mid: 458.0,
    feather_bot_end: 476.0,
};

/// Grouped `Settings -> Vehicle` root layout (fits all 5 OEM groups at `172..412` with zero scroll).
pub const SETTINGS_LIST_VEHICLE_GROUPS: SettingsListLayout = SettingsListLayout {
    row_top: SET_VEHICLE_GROUPS_ROW_TOP,
    row_pitch: SET_VEHICLE_GROUPS_ROW_PITCH,
    visible_rows: SET_VEHICLE_GROUPS_VISIBLE_ROWS,
    pane_top_y: SETTINGS_PANE_TOP_Y,
    scroll_track_top: 166.0,
    scroll_track_bot: 414.0,
    focus_beam_dy: 26.0,
    feather_top0: 130.0,
    feather_top1: 152.0,
    feather_bot0: 446.0,
    feather_bot_mid: 468.0,
    feather_bot_end: 480.0,
};

/// Drilled-in `NavRoute::SettingsGroup` sub-page layout (Horizon Ridge hidden; top `< <Group Name>`).
pub const SETTINGS_LIST_GROUP_SUBPAGE: SettingsListLayout = SettingsListLayout {
    row_top: SET_GROUP_ROW_TOP,
    row_pitch: SET_ROW_PITCH,
    visible_rows: SET_GROUP_VISIBLE_ROWS,
    pane_top_y: SET_GROUP_PANE_TOP_Y,
    scroll_track_top: 92.0,
    scroll_track_bot: 414.0,
    focus_beam_dy: 30.0,
    feather_top0: 66.0,
    feather_top1: 86.0,
    feather_bot0: 424.0,
    feather_bot_mid: 458.0,
    feather_bot_end: 476.0,
};

/// Drilled-in `NavRoute::SettingsWifi` (`<= 5` zero-scroll rows) and `NavRoute::SettingsDeveloper`
/// (`3` zero-scroll rows) layout with bottom feather clipping cleanly at `y = 438` above the
/// unified contextual footer / status notice baseline at `y = 450`.
pub const SETTINGS_LIST_DEVELOPER: SettingsListLayout = SettingsListLayout {
    feather_bot0: 426.0,
    feather_bot_mid: 432.0,
    feather_bot_end: 438.0,
    ..SETTINGS_LIST_GROUP_SUBPAGE
};

/// Settings top category Horizon Ridge band (`y in 64..142`).
pub const HIT_SETTINGS_RAIL: HitRect =
    HitRect::from_bounds(0.0, 64.0, SCREEN_W_F, SETTINGS_PANE_TOP_Y);
/// Half-height tolerance (`±34 px`) for tapping/dragging an active Settings row or inline strip.
pub const SETTINGS_ROW_HALF_HIT_H: f32 = 34.0;

/// Settings slider track endpoints: resting (`448..632`, `184 px`) -> expanded (`296..626`, `330 px`).
pub const SLIDER_REST_X0: f32 = 448.0;
pub const SLIDER_REST_X1: f32 = 632.0;
pub const SLIDER_REST_W: f32 = SLIDER_REST_X1 - SLIDER_REST_X0;
pub const SLIDER_EXPAND_X0: f32 = 296.0;
pub const SLIDER_EXPAND_X1: f32 = 626.0;
pub const SLIDER_EXPAND_W: f32 = SLIDER_EXPAND_X1 - SLIDER_EXPAND_X0;

/// Touch hit-bounds along X for tapping a resting slider vs dragging an expanded inline slider.
pub const SLIDER_REST_HIT_X0: f32 = 428.0;
pub const SLIDER_REST_HIT_X1: f32 = 646.0;
pub const SLIDER_EXPAND_HIT_X0: f32 = 270.0;
pub const SLIDER_EXPAND_HIT_X1: f32 = 660.0;

/// Interpolated `(x0, x1)` track bounds for a Settings slider at expansion progress `expand_w` (`0..=1`).
#[inline]
pub fn slider_track_bounds(expand_w: f32) -> (f32, f32) {
    let x0 = SLIDER_REST_X0 + (SLIDER_EXPAND_X0 - SLIDER_REST_X0) * expand_w;
    let x1 = SLIDER_REST_X1 + (SLIDER_EXPAND_X1 - SLIDER_REST_X1) * expand_w;
    (x0, x1)
}

/// Direct-manipulation touch `HitRect` for an expanded inline Settings slider centered at `row_y`.
#[inline]
pub const fn slider_expanded_hit_rect(row_y: f32) -> HitRect {
    HitRect::from_bounds(
        SLIDER_EXPAND_HIT_X0,
        row_y - SETTINGS_ROW_HALF_HIT_H,
        SLIDER_EXPAND_HIT_X1,
        row_y + SETTINGS_ROW_HALF_HIT_H,
    )
}

/// Map a touch `x` on a resting Settings slider (`448..632`) to normalized `0.0..=1.0`.
#[inline]
pub fn slider_rest_x_to_norm(x: f32) -> f32 {
    ((x - SLIDER_REST_X0) / SLIDER_REST_W).clamp(0.0, 1.0)
}

/// Map a touch `x` on an expanded inline Settings slider (`296..626`) to normalized `0.0..=1.0`.
#[inline]
pub fn slider_expand_x_to_norm(x: f32) -> f32 {
    ((x - SLIDER_EXPAND_X0) / SLIDER_EXPAND_W).clamp(0.0, 1.0)
}

/// Map a normalized slider value `0.0..=1.0` to its expanded inline X focus position (`296..626`).
#[inline]
pub fn slider_expand_norm_to_x(norm: f32) -> f32 {
    SLIDER_EXPAND_X0 + norm.clamp(0.0, 1.0) * SLIDER_EXPAND_W
}

/// Settings -> Phones inline expansion strip geometry (`renderer/settings/` & `state/touch/`).
pub const PHONE_INLINE_EXPAND_EXTRA_H: f32 = 66.0;
pub const PHONE_INLINE_ACTION_DY: f32 = 54.0;
pub const PHONE_INLINE_PRIMARY_X: f32 = 235.0;
pub const PHONE_INLINE_FORGET_X: f32 = 565.0;
pub const PHONE_INLINE_DISMISS_BELOW_DY: f32 = 96.0;

/// Vertical touch strip for an expanded phone row's `[Connect/Disconnect | Forget]` actions.
#[inline]
pub const fn phone_inline_action_band(exp_row_y: f32) -> HitRect {
    let act_y = exp_row_y + PHONE_INLINE_ACTION_DY;
    HitRect::from_bounds(
        0.0,
        act_y - SETTINGS_ROW_HALF_HIT_H,
        SCREEN_W_F,
        act_y + SETTINGS_ROW_HALF_HIT_H,
    )
}
