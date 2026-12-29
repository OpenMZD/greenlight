//! Layout geometry & `HitRect` definitions for the Native Kodo Obsidian Vehicle App & Warnings.

use super::HitRect;
use crate::tokens::TOP_BAR_Y;

/// Vehicle single-row top-bar tab baseline Y (`34 px` = `TOP_BAR_Y`) and tapered cyan underline Y (`54 px`).
pub const VEHICLE_TAB_Y: f32 = TOP_BAR_Y;
pub const VEHICLE_TAB_BEAM_Y: f32 = 54.0;
/// Horizontal centers of the 3-tab layout (`i-ELOOP`, `Maintenance`, `Economy`) when i-ELOOP is equipped.
pub const VEHICLE_TAB_XS_3: [f32; 3] = [188.0, 352.0, 518.0];
/// Horizontal centers of the 2-tab layout (`Maintenance`, `Economy`) on non-i-ELOOP trims.
pub const VEHICLE_TAB_XS_2: [f32; 2] = [268.0, 452.0];
/// Canonical 3-tab horizontal centers alias (matches [`VEHICLE_TAB_XS_3`]).
pub const VEHICLE_TAB_XS: [f32; 3] = VEHICLE_TAB_XS_3;
/// Touch hit-rect spanning the single-row top-bar Vehicle tabs (`482×56 px`, clears `<` Back & top-right CarPlay).
pub const HIT_VEHICLE_TABS: HitRect = HitRect::from_bounds(110.0, 8.0, 592.0, 64.0);

/// Center X coordinate of Vehicle tab `idx` (`0..3`) in the 3-tab layout.
#[inline]
pub const fn vehicle_tab_x(idx: usize) -> f32 {
    match idx {
        0 => VEHICLE_TAB_XS_3[0],
        1 => VEHICLE_TAB_XS_3[1],
        _ => VEHICLE_TAB_XS_3[2],
    }
}

/// Equipment-aware center X coordinate of Vehicle tab `idx` (`0=i-ELOOP, 1=Maintenance, 2=Economy`).
#[inline]
pub const fn vehicle_tab_x_for(idx: usize, has_ieloop: bool) -> f32 {
    if has_ieloop {
        vehicle_tab_x(idx)
    } else if idx <= 1 {
        VEHICLE_TAB_XS_2[0]
    } else {
        VEHICLE_TAB_XS_2[1]
    }
}

/// Map a touch `x` inside [`HIT_VEHICLE_TABS`] to tab index (`0=i-ELOOP, 1=Maintenance, 2=Economy`).
#[inline]
pub fn vehicle_tab_index_at_x_for(x: f32, has_ieloop: bool) -> Option<usize> {
    if x < HIT_VEHICLE_TABS.x0 || x > HIT_VEHICLE_TABS.x1 {
        return None;
    }
    if has_ieloop {
        if x < (VEHICLE_TAB_XS_3[0] + VEHICLE_TAB_XS_3[1]) * 0.5 {
            Some(0)
        } else if x < (VEHICLE_TAB_XS_3[1] + VEHICLE_TAB_XS_3[2]) * 0.5 {
            Some(1)
        } else {
            Some(2)
        }
    } else if (x - VEHICLE_TAB_XS_2[0]).abs() <= 92.0 {
        Some(1)
    } else if (x - VEHICLE_TAB_XS_2[1]).abs() <= 92.0 {
        Some(2)
    } else {
        None
    }
}

/// Map a touch `x` inside [`HIT_VEHICLE_TABS`] to 3-tab index `0..3`.
#[inline]
pub fn vehicle_tab_index_at_x(x: f32) -> Option<usize> {
    vehicle_tab_index_at_x_for(x, true)
}

/// Economy tab confirm-gated `"Reset"` affordance hit-rect (`104×50 px`, header bar `y=270`).
pub const HIT_VEHICLE_ECO_RESET: HitRect = HitRect::from_bounds(468.0, 246.0, 572.0, 296.0);
/// Economy tab `"Recent Drives ›"` / `"15-Min Skyline ›"` chart view toggle hit-rect (`192×50 px`).
pub const HIT_VEHICLE_ECO_CHART_TOGGLE: HitRect = HitRect::from_bounds(572.0, 246.0, 764.0, 296.0);

/// Maintenance tab Concept C geometry (`4` deterministic rows: Oil, Tires, Scheduled, Warnings).
pub const VEHICLE_MAINT_DIVIDER_X: f32 = 344.0;
pub const VEHICLE_MAINT_ROW_COUNT: usize = 4;
pub const VEHICLE_MAINT_WARNINGS_ROW: usize = 3;
pub const VEHICLE_MAINT_ROW_TOP: f32 = 136.0;
pub const VEHICLE_MAINT_ROW_PITCH: f32 = 88.0;
pub const VEHICLE_MAINT_ROW_X0: f32 = 356.0;
pub const VEHICLE_MAINT_ROW_X1: f32 = 762.0;
/// Extended top-bar `< Maintenance` / `< Warnings` back touch target inside Warnings sub-pages
/// (`x = 0..220, y = 0..64`, strictly clear of centered title `x = 400`).
pub const HIT_VEHICLE_SUBPAGE_BACK: HitRect = HitRect::from_bounds(0.0, 0.0, 220.0, 64.0);
/// Proposal B Warnings List interactive horizontal span (`x = 34..766`).
pub const WARNINGS_LIST_ROW_X0: f32 = 34.0;
pub const WARNINGS_LIST_ROW_X1: f32 = 766.0;
pub const WARNINGS_LIST_VISIBLE_ROWS: usize = 4;
/// Proposal B Warning Detail bottom-right `‹ Prev` & `Next ›` touch hit-rects (`120×56` / `100×56 px`),
/// split cleanly at the `·` separator center (`x = 672.0`) between `"‹ Prev"` (`602..655`) and `"Next ›"` (`691..744`).
pub const HIT_WARNING_DETAIL_PREV: HitRect = HitRect::from_bounds(552.0, 412.0, 672.0, 468.0);
pub const HIT_WARNING_DETAIL_NEXT: HitRect = HitRect::from_bounds(672.0, 412.0, 772.0, 468.0);
/// Inline drill-down Distance/Time slider track X endpoints (`124 px` wide, exact `v3.0` match).
pub const VEHICLE_MAINT_SLIDER_X0: f32 = 516.0;
pub const VEHICLE_MAINT_SLIDER_X1: f32 = 640.0;
pub const VEHICLE_MAINT_SLIDER_HIT_X0: f32 = 492.0;
pub const VEHICLE_MAINT_SLIDER_HIT_X1: f32 = 664.0;
/// Left-half top-down Mazda3 chassis touch zone (`x = 56..328`, `y = 112..448`).
pub const HIT_VEHICLE_MAINT_CHASSIS: HitRect = HitRect::from_bounds(56.0, 112.0, 328.0, 448.0);
/// Left-stage 3D Maintenance touch-orbit region (`x = 0..344`, `y = 64..480`; half-open on `x1`).
pub const HIT_VEHICLE_MAINT_3D_STAGE: HitRect =
    HitRect::from_bounds(0.0, 64.0, VEHICLE_MAINT_DIVIDER_X, 480.0);

/// Center Y coordinate of Maintenance tab summary row `idx` (`0..4`: Oil, Tires, Scheduled, Warnings).
#[inline]
pub fn vehicle_maint_row_y(idx: usize) -> f32 {
    VEHICLE_MAINT_ROW_TOP + (idx as f32) * VEHICLE_MAINT_ROW_PITCH
}

/// Touch hit-rect for Maintenance tab summary row `idx` (`406×84 px`).
#[inline]
pub fn vehicle_maint_action_rect(idx: usize) -> HitRect {
    let cy = vehicle_maint_row_y(idx.min(VEHICLE_MAINT_ROW_COUNT - 1));
    HitRect::from_bounds(
        VEHICLE_MAINT_ROW_X0,
        cy - 42.0,
        VEHICLE_MAINT_ROW_X1,
        cy + 42.0,
    )
}

/// Hit-test a tap `(x, y)` against the 4 Maintenance tab summary rows (`0..4`).
#[inline]
pub fn vehicle_maint_action_at(x: f32, y: f32) -> Option<usize> {
    (0..VEHICLE_MAINT_ROW_COUNT).find(|&idx| vehicle_maint_action_rect(idx).contains(x, y))
}

/// Shared vertical layout metrics `(row_top, row_pitch, visible_rows)` for Proposal B Warnings List.
///
/// Uses spacious `98 px` pitch (`y = 148, 246, 344`) when `<= 3` warnings are active, and crisp
/// `82 px` 4-row scroll window (`y = 118, 200, 282, 364`) when `>= 4` warnings are active so rows
/// never overlap the top divider (`y = 66`) or bottom hint (`y = 442`).
#[inline]
pub const fn vehicle_warnings_list_metrics(total_count: usize) -> (f32, f32, usize) {
    if total_count <= 3 {
        (148.0, 98.0, 3)
    } else {
        (118.0, 82.0, WARNINGS_LIST_VISIBLE_ROWS)
    }
}

/// Touch hit-rect for visible Proposal B Warnings List slot `vis_idx` (`0..visible_rows`).
#[inline]
pub fn vehicle_warnings_list_row_rect(vis_idx: usize, total_count: usize) -> HitRect {
    let (row_top, row_pitch, _) = vehicle_warnings_list_metrics(total_count);
    let cy = row_top + (vis_idx as f32) * row_pitch;
    let half_h = row_pitch * 0.5;
    HitRect::from_bounds(
        WARNINGS_LIST_ROW_X0,
        cy - half_h,
        WARNINGS_LIST_ROW_X1,
        cy + half_h,
    )
}

/// Hit-test a tap `(x, y)` against visible Proposal B Warnings List rows (`0..visible_count`).
#[inline]
pub fn vehicle_warnings_list_row_at(
    x: f32,
    y: f32,
    visible_count: usize,
    total_count: usize,
) -> Option<usize> {
    (0..visible_count).find(|&vis_i| {
        vehicle_warnings_list_row_rect(vis_i, total_count).contains_x_incl_y_excl(x, y)
    })
}

/// Center Y coordinate of Concept C inline drill-down row `row_idx` out of `row_count` (`1..=5`).
#[inline]
pub fn vehicle_maint_edit_row_y(row_idx: usize, row_count: usize) -> f32 {
    let (start_y, step) = if row_count >= 5 {
        (216.0, 50.0)
    } else {
        (224.0, 58.0)
    };
    start_y + (row_idx as f32) * step
}

/// Touch hit-rect for Concept C inline drill-down row `row_idx` (`402×48` or `402×56 px`).
#[inline]
pub fn vehicle_maint_edit_row_rect(row_idx: usize, row_count: usize) -> HitRect {
    let cy = vehicle_maint_edit_row_y(row_idx, row_count);
    let half_h = if row_count >= 5 { 24.0 } else { 28.0 };
    HitRect::from_bounds(
        VEHICLE_MAINT_ROW_X0,
        cy - half_h,
        VEHICLE_MAINT_ROW_X1,
        cy + half_h,
    )
}

/// Hit-test a tap `(x, y)` against Concept C inline drill-down rows (`0..row_count`).
#[inline]
pub fn vehicle_maint_edit_row_at(x: f32, y: f32, row_count: usize) -> Option<usize> {
    (0..row_count).find(|&idx| vehicle_maint_edit_row_rect(idx, row_count).contains(x, y))
}

/// Map a touch `x` along the Concept C Maintenance slider track (`516..640`) to `0.0..=1.0`.
#[inline]
pub fn vehicle_maint_slider_x_to_norm(x: f32) -> f32 {
    ((x - VEHICLE_MAINT_SLIDER_X0) / (VEHICLE_MAINT_SLIDER_X1 - VEHICLE_MAINT_SLIDER_X0))
        .clamp(0.0, 1.0)
}

/// Hit-test a tap `(x, y)` on the left-half top-down Mazda3 chassis sculpture to a service index
/// (`0 = Oil`, `1 = Tires`, `2 = Scheduled`).
#[inline]
pub fn vehicle_maint_chassis_service_at(x: f32, y: f32) -> Option<usize> {
    if !HIT_VEHICLE_MAINT_CHASSIS.contains(x, y) {
        return None;
    }
    let dx = (x - 180.0).abs();
    let dy = y - 274.0;
    // Wheel corners: (±56, ±81) in screen space (scaled 0.88 from ±64, ±92).
    if dx >= 38.0 && (dy.abs() >= 40.0 && dy.abs() <= 122.0) {
        return Some(1); // Tires
    }
    // Engine bay / front hood (`y < 236`) -> Oil Change
    if y < 236.0 {
        return Some(0); // Oil
    }
    Some(2) // Scheduled (cabin/chassis)
}
