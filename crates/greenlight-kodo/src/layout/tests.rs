use super::*;
use crate::state::{
    freq_to_x, preset_center_x, settings_cat_index_at_x, settings_cat_x, settings_cat_y,
};
use crate::tokens::{CONFIRM_ACTION_Y, HINGE_HOME_Y, TOP_BAR_RIGHT_X};

#[test]
fn all_hit_rects_fit_800x480_and_meet_automotive_min_target_size() {
    // Every interactive touch hit-rect on the 7" 133-PPI LVDS dash must fit inside 800x480
    // and satisfy ISO 15008 comfortable finger-target dimensions (>= 48 px in both axes).
    let rects: [(&str, HitRect); 32] = [
        ("HIT_TOP_BACK", HIT_TOP_BACK),
        ("HIT_TOP_BACK_GROUP_TITLE", HIT_TOP_BACK_GROUP_TITLE),
        ("HIT_TOP_BACK_MAPS", HIT_TOP_BACK_MAPS),
        ("HIT_TOP_BACK_FM", HIT_TOP_BACK_FM),
        ("HIT_VEHICLE_SUBPAGE_BACK", HIT_VEHICLE_SUBPAGE_BACK),
        ("HIT_WARNING_DETAIL_PREV", HIT_WARNING_DETAIL_PREV),
        ("HIT_WARNING_DETAIL_NEXT", HIT_WARNING_DETAIL_NEXT),
        ("HIT_HOME_CARPLAY_STATUS", HIT_HOME_CARPLAY_STATUS),
        ("HIT_MID_CALL_TIMER", HIT_MID_CALL_TIMER),
        ("HIT_SUB_CARPLAY_STATUS", HIT_SUB_CARPLAY_STATUS),
        ("HIT_MAPS_CARPLAY_STATUS", HIT_MAPS_CARPLAY_STATUS),
        ("HIT_FM_TAB", HIT_FM_TAB),
        ("HIT_USB_TAB", HIT_USB_TAB),
        ("HIT_HOME_BEADS", HIT_HOME_BEADS),
        ("HIT_HOME_DOWN_BUMP", HIT_HOME_DOWN_BUMP),
        ("HIT_HORIZON_BREADCRUMB", HIT_HORIZON_BREADCRUMB),
        ("HIT_PAIRING_HORIZON_CTA", HIT_PAIRING_HORIZON_CTA),
        ("HIT_DEVICE_DOTS_BAND", HIT_DEVICE_DOTS_BAND),
        ("HIT_DEV_HORIZON_CENTER", HIT_DEV_HORIZON_CENTER),
        ("HIT_SETTINGS_RAIL", HIT_SETTINGS_RAIL),
        ("HIT_AUDIO_WAVE", HIT_AUDIO_WAVE),
        ("HIT_MAPS_ZOOM_PLUS", HIT_MAPS_ZOOM_PLUS),
        ("HIT_MAPS_ZOOM_MINUS", HIT_MAPS_ZOOM_MINUS),
        ("HIT_MAPS_COMPASS", HIT_MAPS_COMPASS),
        ("HIT_MAPS_RECENTER", HIT_MAPS_RECENTER),
        ("HIT_CARPLAY_OEM_RETURN", HIT_CARPLAY_OEM_RETURN),
        ("HIT_VOL_CRESCENT", HIT_VOL_CRESCENT),
        ("HIT_OVERLAY_ACTION_BAND", HIT_OVERLAY_ACTION_BAND),
        ("HIT_VEHICLE_TABS", HIT_VEHICLE_TABS),
        ("HIT_VEHICLE_ECO_RESET", HIT_VEHICLE_ECO_RESET),
        ("HIT_VEHICLE_ECO_CHART_TOGGLE", HIT_VEHICLE_ECO_CHART_TOGGLE),
        ("HIT_VEHICLE_MAINT_CHASSIS", HIT_VEHICLE_MAINT_CHASSIS),
    ];

    for (name, r) in rects {
        assert!(
            r.within_viewport(),
            "{name} ({r:?}) escapes 800x480 logical viewport"
        );
        assert!(
            r.width() >= TOUCH_TARGET_MIN && r.height() >= TOUCH_TARGET_MIN,
            "{name} ({:.1}x{:.1}) violates TOUCH_TARGET_MIN ({TOUCH_TARGET_MIN}px) floor",
            r.width(),
            r.height()
        );
    }

    // Dynamic / overlay rects also stay inside 800x480 and meet TOUCH_TARGET_MIN
    assert!(HOME_MERCURY_QUAD.within_viewport());
    assert!(VOL_VEIL_QUAD.within_viewport());
    let slider_rect = slider_expanded_hit_rect(SET_ROW_TOP);
    let phone_band = phone_inline_action_band(SET_ROW_TOP);
    let phone_left = HitRect::from_bounds(0.0, phone_band.y0, SCREEN_CENTER_X, phone_band.y1);
    let phone_right =
        HitRect::from_bounds(SCREEN_CENTER_X, phone_band.y0, SCREEN_W_F, phone_band.y1);
    let dynamic_rects: [(&str, HitRect); 12] = [
        ("HIT_CONFIRM_ACTION_LIST", HIT_CONFIRM_ACTION_LIST),
        ("confirm_2_row_0", confirm_action_hit_rect(2, 0)),
        ("confirm_2_row_1", confirm_action_hit_rect(2, 1)),
        ("confirm_3_row_0", confirm_action_hit_rect(3, 0)),
        ("confirm_3_row_1", confirm_action_hit_rect(3, 1)),
        ("confirm_3_row_2", confirm_action_hit_rect(3, 2)),
        ("HIT_STANDBY_PAIRING_CTA", HIT_STANDBY_PAIRING_CTA),
        ("HIT_STANDBY_FAULT_CTA", HIT_STANDBY_FAULT_CTA),
        ("HIT_STANDBY_DEVICE_LIST", HIT_STANDBY_DEVICE_LIST),
        ("slider_expanded_hit_rect", slider_rect),
        ("phone_inline_left", phone_left),
        ("phone_inline_right", phone_right),
    ];
    for (name, r) in dynamic_rects {
        assert!(
            r.within_viewport(),
            "{name} ({r:?}) escapes 800x480 logical viewport"
        );
        assert!(
            r.width() >= TOUCH_TARGET_MIN && r.height() >= TOUCH_TARGET_MIN,
            "{name} ({:.1}x{:.1}) violates TOUCH_TARGET_MIN ({TOUCH_TARGET_MIN}px) floor",
            r.width(),
            r.height()
        );
    }
    // Non-overlapping Maps +/- zoom targets (56px pitch) & full-height row pitches
    assert_eq!(HIT_MAPS_ZOOM_PLUS.y1, HIT_MAPS_ZOOM_MINUS.y0);
    const {
        assert!(SET_ROW_PITCH >= TOUCH_TARGET_MIN);
        assert!(SET_VEHICLE_GROUPS_ROW_PITCH >= TOUCH_TARGET_MIN);
        assert!(STANDBY_ROW_PITCH >= TOUCH_TARGET_MIN);
        assert!(HIT_TOP_BACK_GROUP_TITLE.x1 < HIT_MID_CALL_TIMER.x0);
    }
    for layout in [
        SETTINGS_LIST_STANDARD,
        SETTINGS_LIST_VEHICLE_GROUPS,
        SETTINGS_LIST_GROUP_SUBPAGE,
    ] {
        assert!(layout.row_pitch >= TOUCH_TARGET_MIN);
        assert!(layout.pane_top_y >= HIT_TOP_BACK.y1);
        let last_row_y = layout.row_top + ((layout.visible_rows - 1) as f32) * layout.row_pitch;
        assert!(last_row_y + layout.focus_beam_dy < SCREEN_H_F);
    }
}

fn verify_top_bar_anchors() {
    assert!(HIT_TOP_BACK.contains_half_open(BACK_CHEVRON_X, BACK_CHEVRON_Y));
    assert!(HIT_TOP_BACK_MAPS.contains_half_open(BACK_CHEVRON_X, BACK_CHEVRON_Y));
    assert!(HIT_TOP_BACK_FM.contains_half_open(BACK_CHEVRON_X, BACK_CHEVRON_Y));
    assert!(HIT_HOME_CARPLAY_STATUS.contains_half_open(HOME_STATUS_DOT_X, TOP_BAR_Y));
    assert!(HIT_HOME_CARPLAY_STATUS.contains_half_open(HOME_WIFI_X, TOP_BAR_Y));
    assert!(HIT_MID_CALL_TIMER.contains(SCREEN_CENTER_X, TOP_BAR_Y));
    let sub_dot_x = SUB_WIFI_MAX_X - SUB_STATUS_DOT_OFFSET_X;
    assert!(HIT_SUB_CARPLAY_STATUS.contains_x_incl_y_excl(sub_dot_x, TOP_BAR_Y));
    assert!(HIT_SUB_CARPLAY_STATUS.contains_x_incl_y_excl(SUB_WIFI_MAX_X, TOP_BAR_Y));
    assert!(HIT_MAPS_CARPLAY_STATUS.contains_x_incl_y_excl(sub_dot_x, TOP_BAR_Y));
    assert!(HIT_MAPS_CARPLAY_STATUS.contains_x_incl_y_excl(SUB_WIFI_MAX_X, TOP_BAR_Y));
    // FM & USB tab text centers (left-aligned labels starting at FM_TAB_TEXT_X / USB_TAB_TEXT_X)
    assert!(HIT_FM_TAB.contains_half_open(FM_TAB_TEXT_X + 16.0, TOP_BAR_Y));
    assert!(HIT_USB_TAB.contains_half_open(USB_TAB_TEXT_X + 24.0, TOP_BAR_Y));
    // Non-overlapping adjacency between FM Back, FM tab, and USB tab
    assert_eq!(HIT_TOP_BACK_FM.x1, HIT_FM_TAB.x0);
    assert_eq!(HIT_FM_TAB.x1, HIT_USB_TAB.x0);
    // Tightened top-bar right clock anchor & clear separation from Vehicle tabs and scroll track
    const {
        assert!(HIT_VEHICLE_TABS.x1 < HIT_SUB_CARPLAY_STATUS.x0);
        assert!(SUB_WIFI_MAX_X + 11.0 < TOP_BAR_RIGHT_X - 50.0);
        assert!(SETTINGS_LIST_STANDARD.scroll_track_top > HIT_SUB_CARPLAY_STATUS.y1);
        assert!(SETTINGS_LIST_GROUP_SUBPAGE.scroll_track_top > HIT_SUB_CARPLAY_STATUS.y1);
    }
}

fn verify_home_and_horizon_anchors() {
    for i in 0..5 {
        let bx = home_bead_x(i);
        assert!(HOME_MERCURY_QUAD.contains(bx, HOME_BEAD_Y));
        assert!(HIT_HOME_BEADS.contains(bx, HOME_BEAD_Y));
        assert_eq!(home_bead_index_at_x(bx, 5), i);
    }
    assert!(HIT_HOME_DOWN_BUMP.contains(SCREEN_CENTER_X, HOME_DOWN_CHEVRON_Y));
    assert!(HIT_HORIZON_BREADCRUMB.contains_x_incl_y_excl(SCREEN_CENTER_X, HORIZON_BREADCRUMB_Y));
    assert!(
        HIT_HORIZON_BREADCRUMB
            .contains_x_incl_y_excl(SCREEN_CENTER_X, HORIZON_BREADCRUMB_CHEVRON_Y)
    );
    assert!(HIT_PAIRING_HORIZON_CTA.contains(SCREEN_CENTER_X, PAIRING_CTA_STOP_Y));
    assert!(HIT_PAIRING_HORIZON_CTA.contains(SCREEN_CENTER_X, PAIRING_CTA_RETRY_Y));
    assert!(HIT_DEV_HORIZON_CENTER.contains(SCREEN_CENTER_X, 362.0));
    assert!(HIT_DEV_HORIZON_CENTER.contains(SCREEN_CENTER_X, 392.0));
    assert_eq!(HIT_DEV_HORIZON_CENTER.y1, HIT_DEVICE_DOTS_BAND.y0);
    for total in 1..=6 {
        for i in 0..total {
            let dx = device_dot_x(i, total);
            assert!(HIT_DEVICE_DOTS_BAND.contains(dx, DEVICE_DOT_Y));
            assert_eq!(device_dot_index_at(dx, DEVICE_DOT_Y, total), Some(i));
        }
    }
}

fn verify_settings_and_audio_anchors() {
    for count in [4usize, 5usize] {
        for i in 0..count {
            let cx = settings_cat_x(i, count);
            let cy = settings_cat_y(cx);
            assert!(HIT_SETTINGS_RAIL.contains_half_open(cx, cy));
            assert_eq!(settings_cat_index_at_x(cx, count), Some(i));
        }
    }
    let (rx0, rx1) = slider_track_bounds(0.0);
    let (ex0, ex1) = slider_track_bounds(1.0);
    assert_eq!((rx0, rx1), (SLIDER_REST_X0, SLIDER_REST_X1));
    assert_eq!((ex0, ex1), (SLIDER_EXPAND_X0, SLIDER_EXPAND_X1));
    let exp_rect = slider_expanded_hit_rect(SET_ROW_TOP);
    assert!(exp_rect.contains(ex0, SET_ROW_TOP));
    assert!(exp_rect.contains(ex1, SET_ROW_TOP));
    assert!((slider_expand_x_to_norm(slider_expand_norm_to_x(0.35)) - 0.35).abs() < 1e-5);
    assert!((slider_rest_x_to_norm((rx0 + rx1) * 0.5) - 0.5).abs() < 1e-5);

    let phone_band = phone_inline_action_band(SET_ROW_TOP);
    assert!(phone_band.contains(PHONE_INLINE_PRIMARY_X, SET_ROW_TOP + PHONE_INLINE_ACTION_DY));
    assert!(phone_band.contains(PHONE_INLINE_FORGET_X, SET_ROW_TOP + PHONE_INLINE_ACTION_DY));
    const {
        assert!(PHONE_INLINE_PRIMARY_X < SCREEN_CENTER_X);
        assert!(PHONE_INLINE_FORGET_X >= SCREEN_CENTER_X);
    }

    assert!(HIT_AUDIO_WAVE.contains(SCREEN_CENTER_X, HINGE_HOME_Y));
    assert!(HIT_AUDIO_WAVE.contains(freq_to_x(98.1), HINGE_HOME_Y));
    for i in 0..6 {
        let px = preset_center_x(i);
        assert!((0.0..=SCREEN_W_F).contains(&px));
    }
    for i in 0..4 {
        let ux = usb_track_center_x(i);
        assert_eq!(usb_track_index_at_x(ux, 4), Some(i));
    }
}

fn verify_maps_standby_and_confirm_anchors() {
    assert!(HIT_MAPS_ZOOM_PLUS.contains(MAPS_ZOOM_X, MAPS_ZOOM_PLUS_Y));
    assert!(HIT_MAPS_ZOOM_MINUS.contains(MAPS_ZOOM_X, MAPS_ZOOM_MINUS_Y));
    assert!(HIT_MAPS_COMPASS.contains(MAPS_COMPASS_X, MAPS_COMPASS_Y));
    assert!(HIT_MAPS_RECENTER.contains(MAPS_RECENTER_X, MAPS_RECENTER_Y));

    assert!(HIT_STANDBY_PAIRING_CTA.contains(SCREEN_CENTER_X, PAIRING_CTA_STOP_Y));
    assert!(HIT_STANDBY_FAULT_CTA.contains(SCREEN_CENTER_X, 378.0));
    assert!(HIT_VOL_CRESCENT.contains(740.0, VOL_TOUCH_Y_TOP));
    assert!(HIT_VOL_CRESCENT.contains(740.0, VOL_TOUCH_Y_BOT));
    assert_eq!(VOL_VEIL_SCISSOR_X as f32, VOL_VEIL_QUAD.x0);
    assert_eq!(VOL_VEIL_SCISSOR_W as f32, VOL_VEIL_QUAD.width());

    assert!(HIT_OVERLAY_ACTION_BAND.contains(SCREEN_CENTER_X, CONFIRM_ACTION_Y));
    assert_eq!(confirm_action_y(2, 0), 201.0);
    assert_eq!(confirm_action_y(2, 1), 279.0);
    assert_eq!(confirm_action_y(3, 0), 162.0);
    assert_eq!(confirm_action_y(3, 1), 240.0);
    assert_eq!(confirm_action_y(3, 2), 318.0);
    assert_eq!(confirm_touch_action_idx(2, 580.0, 201.0), Some(0));
    assert_eq!(confirm_touch_action_idx(2, 580.0, 279.0), Some(1));
    assert_eq!(confirm_touch_action_idx(2, 200.0, 201.0), None);
    assert_eq!(confirm_touch_action_idx(3, 580.0, 162.0), Some(0));
    assert_eq!(confirm_touch_action_idx(3, 580.0, 240.0), Some(1));
    assert_eq!(confirm_touch_action_idx(3, 580.0, 318.0), Some(2));
    assert_eq!(confirm_touch_action_idx(3, 580.0, 80.0), None);
    assert_eq!(confirm_touch_action_idx(3, 580.0, 420.0), None);
    assert_eq!(
        confirm_action_hit_rect(3, 0).y1,
        confirm_action_hit_rect(3, 1).y0
    );
    assert_eq!(
        confirm_action_hit_rect(3, 1).y1,
        confirm_action_hit_rect(3, 2).y0
    );
}

fn verify_vehicle_and_warnings_anchors() {
    for i in 0..3 {
        let tx = vehicle_tab_x_for(i, true);
        assert!(HIT_VEHICLE_TABS.contains(tx, VEHICLE_TAB_Y));
        assert_eq!(vehicle_tab_index_at_x_for(tx, true), Some(i));
    }
    for i in [1usize, 2usize] {
        let tx = vehicle_tab_x_for(i, false);
        assert!(HIT_VEHICLE_TABS.contains(tx, VEHICLE_TAB_Y));
        assert_eq!(vehicle_tab_index_at_x_for(tx, false), Some(i));
    }
    assert_eq!(HIT_VEHICLE_ECO_RESET.x1, HIT_VEHICLE_ECO_CHART_TOGGLE.x0);
    for i in 0..VEHICLE_MAINT_ROW_COUNT {
        let r = vehicle_maint_action_rect(i);
        assert!(r.within_viewport());
        assert!(r.width() >= TOUCH_TARGET_MIN && r.height() >= TOUCH_TARGET_MIN);
        let (cx, cy) = r.center();
        assert_eq!(vehicle_maint_action_at(cx, cy), Some(i));
    }
    for count in [1usize, 3, 4, 10] {
        let (_, _, vis_rows) = vehicle_warnings_list_metrics(count);
        let visible_count = vis_rows.min(count);
        for slot in 0..visible_count {
            let r = vehicle_warnings_list_row_rect(slot, count);
            assert!(r.within_viewport());
            assert!(r.width() >= TOUCH_TARGET_MIN && r.height() >= TOUCH_TARGET_MIN);
            let (cx, cy) = r.center();
            assert_eq!(
                vehicle_warnings_list_row_at(cx, cy, visible_count, count),
                Some(slot)
            );
        }
    }
    assert!(HIT_VEHICLE_SUBPAGE_BACK.within_viewport());
    const {
        assert!(
            HIT_WARNING_DETAIL_PREV.x1 <= HIT_WARNING_DETAIL_NEXT.x0,
            "Warning detail Prev and Next hit rects must not overlap"
        );
    }
    // Verify exact visual glyph spans of `"‹ Prev   ·   Next ›"` (`18 px Medium`, right @ 744)
    // land cleanly inside their respective half-open touch targets without clipping.
    assert!(HIT_WARNING_DETAIL_PREV.contains_half_open(602.3, 438.0));
    assert!(HIT_WARNING_DETAIL_PREV.contains_half_open(654.8, 438.0));
    assert!(!HIT_WARNING_DETAIL_PREV.contains_half_open(672.0, 438.0));
    assert!(HIT_WARNING_DETAIL_NEXT.contains_half_open(672.0, 438.0));
    assert!(HIT_WARNING_DETAIL_NEXT.contains_half_open(690.7, 438.0));
    assert!(HIT_WARNING_DETAIL_NEXT.contains_half_open(744.0, 438.0));
    for count in [1usize, 3, 4, 5] {
        for r_i in 0..count {
            let r = vehicle_maint_edit_row_rect(r_i, count);
            assert!(r.within_viewport());
            assert!(r.width() >= TOUCH_TARGET_MIN && r.height() >= TOUCH_TARGET_MIN);
            let (cx, cy) = r.center();
            assert_eq!(vehicle_maint_edit_row_at(cx, cy, count), Some(r_i));
        }
    }
}

#[test]
fn every_interactive_visual_anchor_lands_strictly_inside_its_hit_rect() {
    verify_top_bar_anchors();
    verify_home_and_horizon_anchors();
    verify_settings_and_audio_anchors();
    verify_maps_standby_and_confirm_anchors();
    verify_vehicle_and_warnings_anchors();
}

#[test]
fn confirm_center_pull_shift_symmetry_shifted_hit_rects_and_tracked_union() {
    // 2-row symmetry: focus 0 (201.0) pulls +12.48 px down toward 240.0; focus 1 (279.0) pulls -12.48 px up.
    let s2_0 = confirm_list_shift_y(confirm_action_y(2, 0));
    let s2_1 = confirm_list_shift_y(confirm_action_y(2, 1));
    assert!((s2_0 - 12.48).abs() < 1e-4, "expected +12.48, got {s2_0}");
    assert!((s2_1 + 12.48).abs() < 1e-4, "expected -12.48, got {s2_1}");
    assert!((s2_0 + s2_1).abs() < 1e-5);

    // 3-row symmetry: focus 0 (162.0) pulls +24.96 px; focus 1 (240.0) stays 0.0; focus 2 (318.0) pulls -24.96 px.
    let s3_0 = confirm_list_shift_y(confirm_action_y(3, 0));
    let s3_1 = confirm_list_shift_y(confirm_action_y(3, 1));
    let s3_2 = confirm_list_shift_y(confirm_action_y(3, 2));
    assert!((s3_0 - 24.96).abs() < 1e-4, "expected +24.96, got {s3_0}");
    assert!(s3_1.abs() < 1e-5, "expected 0.0, got {s3_1}");
    assert!((s3_2 + 24.96).abs() < 1e-4, "expected -24.96, got {s3_2}");
    assert!((s3_0 + s3_2).abs() < 1e-5);

    // Shifted hit-rects stay strictly inside 800x480, contiguous, and match shifted touch mapping.
    for count in [2u8, 3u8] {
        for focus in 0..count {
            let shift = confirm_list_shift_y(confirm_action_y(count, focus));
            for idx in 0..count {
                let r = confirm_action_hit_rect_shifted(count, idx, shift);
                assert!(r.within_viewport(), "count={count} focus={focus} idx={idx}");
                assert!(r.width() >= TOUCH_TARGET_MIN && r.height() >= TOUCH_TARGET_MIN);
                let (cx, cy) = r.center();
                assert_eq!(
                    confirm_touch_action_idx_shifted(count, cx, cy, shift),
                    Some(idx)
                );
                if idx + 1 < count {
                    let next = confirm_action_hit_rect_shifted(count, idx + 1, shift);
                    assert!((r.y1 - next.y0).abs() < 1e-4);
                }
            }
            assert_eq!(
                confirm_touch_action_idx_shifted(count, 200.0, 240.0, shift),
                None
            );
            assert_eq!(
                confirm_touch_action_idx_shifted(count, f32::NAN, 240.0, shift),
                None
            );
            assert_eq!(
                confirm_touch_action_idx_shifted(count, 580.0, f32::NAN, shift),
                None
            );
            assert_eq!(
                confirm_touch_action_idx_shifted(count, 580.0, 240.0, f32::NAN),
                None
            );
        }
    }

    // Swept union for 3-row Install (idx 2) gliding from focus=0 (+24.96) to focus=2 (-24.96):
    // stationary finger near outer edge (y=365) stays inside, while row 1 center (y=215) is outside.
    let tracked = confirm_action_tracked_hit_rect(3, 2, s3_0, s3_2);
    assert!(tracked.contains(580.0, 365.0));
    assert!(tracked.contains(580.0, 293.0));
    assert!(!tracked.contains(580.0, 215.0));
    assert!(!tracked.contains(580.0, 390.0));
    assert!(!tracked.contains(380.0, 318.0));
}
