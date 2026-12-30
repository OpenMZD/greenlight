//! Layout geometry & `HitRect` definitions for Audio, Maps, CarPlay Standby, Volume HUD & Overlays.

use super::{HitRect, SCREEN_H_F, SCREEN_W_F};
use crate::tokens::{CONFIRM_B3_DIVIDER_X, CONFIRM_B3_ROW_PITCH, SCREEN_CENTER_X};

// ---------------------------------------------------------------------------
// 4. Audio (FM Radio & USB Music)
// ---------------------------------------------------------------------------

/// Horizontal woven silk wave span (`x = 36..764`, width `728 px`) for FM tuning & USB scrubbing.
pub const AUDIO_WAVE_X0: f32 = 36.0;
pub const AUDIO_WAVE_W: f32 = 728.0;
pub const AUDIO_WAVE_X1: f32 = AUDIO_WAVE_X0 + AUDIO_WAVE_W;
/// FM tuner frequency scale endpoints in MHz (`87.5..=108.5`, span `21.0 MHz`).
pub const FM_FREQ_MIN: f32 = 87.5;
pub const FM_FREQ_MAX: f32 = 108.5;
pub const FM_FREQ_SPAN: f32 = FM_FREQ_MAX - FM_FREQ_MIN;

/// Direct-scrub / fine-tune touch band straddling the woven silk wave (`y = 210..=332`, hinge `266`).
pub const HIT_AUDIO_WAVE: HitRect = HitRect::from_bounds(0.0, 210.0, SCREEN_W_F, 332.0);
/// Bottom shelf top boundary (`y > 345`) for FM presets & USB track selector.
pub const AUDIO_BOTTOM_SHELF_TOP_Y: f32 = 345.0;

/// FM 6-preset horizontal spacing (`68.0 + idx * 132.8`).
pub const FM_PRESET_START_X: f32 = 68.0;
pub const FM_PRESET_PITCH: f32 = 132.8;

/// USB 4-track bottom strip horizontal spacing (`115.0 + idx * 190.0`).
pub const USB_TRACK_START_X: f32 = 115.0;
pub const USB_TRACK_PITCH: f32 = 190.0;

/// Center X coordinate for visible USB track slot `idx` (`0..4`).
#[inline]
pub fn usb_track_center_x(idx: usize) -> f32 {
    USB_TRACK_START_X + (idx as f32) * USB_TRACK_PITCH
}

/// Map a tap `x` on the USB bottom shelf to track index `0..count`.
#[inline]
pub fn usb_track_index_at_x(x: f32, count: usize) -> Option<usize> {
    let i = ((x - USB_TRACK_START_X) / USB_TRACK_PITCH).round() as isize;
    if i >= 0 && (i as usize) < count {
        Some(i as usize)
    } else {
        None
    }
}

/// Map a normalized horizontal wave fraction along [`AUDIO_WAVE_X0`]..[`AUDIO_WAVE_X1`].
#[inline]
pub fn audio_wave_x_to_frac(x: f32) -> f32 {
    (x - AUDIO_WAVE_X0) / AUDIO_WAVE_W
}

// ---------------------------------------------------------------------------
// 5. Offline Vector Maps Quiet Edge HUD (`maps/`, `state/touch/`)
// ---------------------------------------------------------------------------

/// Right-margin single-finger touch zoom centers (`+` at `758, 212`; `-` at `758, 268`).
pub const MAPS_ZOOM_X: f32 = 758.0;
pub const MAPS_ZOOM_PLUS_Y: f32 = 212.0;
pub const MAPS_ZOOM_MINUS_Y: f32 = 268.0;
pub const HIT_MAPS_ZOOM_PLUS: HitRect = HitRect::from_bounds(730.0, 184.0, SCREEN_W_F, 240.0);
pub const HIT_MAPS_ZOOM_MINUS: HitRect = HitRect::from_bounds(730.0, 240.0, SCREEN_W_F, 296.0);

/// Bottom-right North compass needle center `(758, 446)` & touch hit-rect.
pub const MAPS_COMPASS_X: f32 = 758.0;
pub const MAPS_COMPASS_Y: f32 = 446.0;
pub const HIT_MAPS_COMPASS: HitRect = HitRect::from_bounds(720.0, 412.0, SCREEN_W_F, SCREEN_H_F);

/// Bottom-center `"Recenter"` whisper baseline `(400, 445)` & touch hit-rect (`180×66`).
pub const MAPS_RECENTER_X: f32 = SCREEN_CENTER_X;
pub const MAPS_RECENTER_Y: f32 = 445.0;
pub const HIT_MAPS_RECENTER: HitRect = HitRect::from_bounds(310.0, 414.0, 490.0, SCREEN_H_F);

// ---------------------------------------------------------------------------
// 6. CarPlay OEM Return & CarPlay Standby (`standby.rs`, `state/touch/`)
// ---------------------------------------------------------------------------

/// Bottom-left CarPlay OEM return corner (`x < 84 && y > 395`).
pub const HIT_CARPLAY_OEM_RETURN: HitRect = HitRect::from_bounds(0.0, 395.0, 84.0, SCREEN_H_F);

/// CarPlay Standby device-list ridge & row vertical pitch.
pub const STANDBY_RIDGE_Y: f32 = 178.0;
pub const STANDBY_ROW_TOP: f32 = 224.0;
pub const STANDBY_ROW_PITCH: f32 = 68.0;
pub const HIT_STANDBY_PAIRING_CTA: HitRect =
    HitRect::from_bounds(0.0, 360.0, SCREEN_W_F, SCREEN_H_F);
pub const HIT_STANDBY_FAULT_CTA: HitRect = HitRect::from_bounds(0.0, 330.0, SCREEN_W_F, SCREEN_H_F);
pub const HIT_STANDBY_DEVICE_LIST: HitRect =
    HitRect::from_bounds(0.0, STANDBY_RIDGE_Y, SCREEN_W_F, SCREEN_H_F);

// ---------------------------------------------------------------------------
// 7. Volume HUD v2 Macro Right Crescent (`renderer/`, `overlays/`, `touch/`)
// ---------------------------------------------------------------------------

/// Scissor-clipped frosted right-wing quad bounds (`x = 528..800`, `272×480`).
pub const VOL_VEIL_QUAD: HitRect = HitRect::from_bounds(528.0, 0.0, SCREEN_W_F, SCREEN_H_F);
pub const VOL_VEIL_SCISSOR_X: i32 = 528;
pub const VOL_VEIL_SCISSOR_W: i32 = 272;

/// Macro Right Crescent vertical drag span (`240 ± 404 * sin(0.505) ≈ 44..436`, `392 px` tall).
pub const VOL_TOUCH_Y_TOP: f32 = 44.0;
pub const VOL_TOUCH_Y_BOT: f32 = 436.0;
/// Active Macro Right Crescent direct-manipulation vertical drag zone (`x >= 680, y = 34..=446`).
pub const HIT_VOL_CRESCENT: HitRect = HitRect::from_bounds(
    680.0,
    VOL_TOUCH_Y_TOP - 10.0,
    SCREEN_W_F,
    VOL_TOUCH_Y_BOT + 10.0,
);

// ---------------------------------------------------------------------------
// 8. Focus Confirmation & Step-3 Lifecycle Overlays (`overlays/`, `touch/`)
// ---------------------------------------------------------------------------

/// Spacious lower action band (`y >= 330`) for Step-3 Lifecycle `[Done]`.
pub const HIT_OVERLAY_ACTION_BAND: HitRect =
    HitRect::from_bounds(0.0, 330.0, SCREEN_W_F, SCREEN_H_F);

/// Bottom focused action (`Cancel` / `Done`) hit-rect on `NavRoute::SettingsDevWifiQr` (`200 x 84 px`).
pub const HIT_DEV_QR_ACTION: HitRect = HitRect::from_bounds(360.0, 364.0, 560.0, 448.0);

/// Right-column interactive touch zone for B3 spatial-split Confirm / USB Overlays (`x >= 412`).
pub const HIT_CONFIRM_ACTION_LIST: HitRect =
    HitRect::from_bounds(CONFIRM_B3_DIVIDER_X, 123.0, SCREEN_W_F, 357.0);

/// Subtle center-pull vertical translation factor for B3 confirmation dialogs (`32%` toward `y = 240`).
pub const CONFIRM_CENTER_PULL_FACTOR: f32 = 0.32;

/// Canonical row center Y for B3 vertical Confirm / USB Overlay actions (`78 px` pitch centered in `480 px`):
/// - 2 actions: `[201.0, 279.0]`
/// - 3 actions: `[162.0, 240.0, 318.0]`
#[inline]
pub const fn confirm_action_y(action_count: u8, focus_idx: u8) -> f32 {
    let count = if action_count >= 3 { 3 } else { 2 };
    let idx = if focus_idx >= count {
        count - 1
    } else {
        focus_idx
    };
    let first_y = 240.0 - 0.5 * ((count - 1) as f32) * CONFIRM_B3_ROW_PITCH;
    first_y + (idx as f32) * CONFIRM_B3_ROW_PITCH
}

/// Subtle vertical translation applied uniformly to the B3 confirmation action stack and focus
/// beam so the focused row glides gently toward vertical center (`y = 240.0`).
///
/// - 2 actions (`201.0 / 279.0`): shifts `+12.48 px` / `-12.48 px`
/// - 3 actions (`162.0 / 240.0 / 318.0`): shifts `+24.96 px` / `0.0 px` / `-24.96 px`
#[inline]
pub const fn confirm_list_shift_y(focus_y: f32) -> f32 {
    (240.0 - focus_y) * CONFIRM_CENTER_PULL_FACTOR
}

/// Shifted touch hit-rect for B3 Confirm / USB Overlay action row `idx` (`388 x 78 px`)
/// accounting for [`confirm_list_shift_y`].
#[inline]
pub const fn confirm_action_hit_rect_shifted(action_count: u8, idx: u8, shift_y: f32) -> HitRect {
    let cy = confirm_action_y(action_count, idx) + shift_y;
    let half_h = CONFIRM_B3_ROW_PITCH * 0.5;
    HitRect::from_bounds(CONFIRM_B3_DIVIDER_X, cy - half_h, SCREEN_W_F, cy + half_h)
}

/// Canonical touch hit-rect for B3 Confirm / USB Overlay action row `idx` (`388 x 78 px`).
#[inline]
pub const fn confirm_action_hit_rect(action_count: u8, idx: u8) -> HitRect {
    confirm_action_hit_rect_shifted(action_count, idx, 0.0)
}

/// Map a touchscreen coordinate `(x, y)` to a B3 Confirm / USB Overlay row index (`0..count`),
/// accounting for the live vertical center-pull offset `shift_y = confirm_list_shift_y(focus_y)`.
#[inline]
pub const fn confirm_touch_action_idx_shifted(
    action_count: u8,
    x: f32,
    y: f32,
    shift_y: f32,
) -> Option<u8> {
    let count = if action_count >= 3 { 3 } else { 2 };
    if !(x >= CONFIRM_B3_DIVIDER_X && x <= SCREEN_W_F) {
        return None;
    }
    let half_h = CONFIRM_B3_ROW_PITCH * 0.5;
    let top = confirm_action_y(count, 0) + shift_y - half_h;
    let bot = confirm_action_y(count, count - 1) + shift_y + half_h;
    if !(y >= top && y <= bot) {
        return None;
    }
    let raw = ((y - top) / CONFIRM_B3_ROW_PITCH) as u8;
    if raw >= count {
        Some(count - 1)
    } else {
        Some(raw)
    }
}

/// Active touch-tracking hit-rect for confirm action row `idx` spanning the swept vertical
/// union between its position at touch-down (`down_shift_y`) and its live position
/// (`live_shift_y`), so a stationary finger never self-cancels while the row glides toward center.
#[inline]
pub const fn confirm_action_tracked_hit_rect(
    action_count: u8,
    idx: u8,
    down_shift_y: f32,
    live_shift_y: f32,
) -> HitRect {
    let down = confirm_action_hit_rect_shifted(action_count, idx, down_shift_y);
    let live = confirm_action_hit_rect_shifted(action_count, idx, live_shift_y);
    let y0 = if down.y0 < live.y0 { down.y0 } else { live.y0 };
    let y1 = if down.y1 > live.y1 { down.y1 } else { live.y1 };
    HitRect::from_bounds(CONFIRM_B3_DIVIDER_X, y0, SCREEN_W_F, y1)
}

/// Map a touchscreen coordinate `(x, y)` to a B3 Confirm / USB Overlay row index (`0..count`),
/// returning `None` if outside the right-column action rows.
#[inline]
pub const fn confirm_touch_action_idx(action_count: u8, x: f32, y: f32) -> Option<u8> {
    confirm_touch_action_idx_shifted(action_count, x, y, 0.0)
}
