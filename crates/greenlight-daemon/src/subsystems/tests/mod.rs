// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit test suite for [`GuestSubsystems`] and its owned CarPlay/GNSS/HUD/button sub-controllers.

mod audio_and_nav_tests;
mod buttons_and_pairing_tests;
mod focus_and_modes_tests;
mod location_and_icons_tests;
mod reverse_and_wake_tests;
mod session_id_tests;
mod wifi_sta_evict_tests;

use greenlight_carplay::{
    CarPlayManeuverType, CarPlayRouteGuidance, CarPlayRouteState, Entity, ModeStateSnapshot,
};

pub(super) fn mode_snapshot(
    screen_owner: Entity,
    screen_permanent_owner: Entity,
    screen_borrowed: bool,
) -> ModeStateSnapshot {
    ModeStateSnapshot {
        carplay_connected: true,
        screen_owner,
        screen_permanent_owner,
        screen_borrowed,
        main_audio_owner: Entity::Accessory,
        main_audio_permanent_owner: Entity::Accessory,
        main_audio_borrowed: false,
        turn_by_turn: None,
        phone_call: None,
        speech: None,
        reverse_active: false,
    }
}

pub(super) fn base_route_guidance(
    route_state: CarPlayRouteState,
    maneuver: CarPlayManeuverType,
) -> CarPlayRouteGuidance {
    CarPlayRouteGuidance {
        route_state,
        maneuver,
        distance_to_maneuver_m: None,
        distance_units: None,
        road_name: None,
        current_road_name: None,
        destination_name: None,
        speed_limit_kph: None,
        eta_seconds: None,
        distance_display: None,
        maneuver_state: None,
        driving_side_left: None,
        junction_type: None,
        junction_exit_angle_deg: None,
        maneuver_raw_code: None,
    }
}
