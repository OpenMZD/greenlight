// SPDX-License-Identifier: GPL-3.0-or-later
//! CarPlay iAP2 Route Guidance -> Mazda Active Driving Display (HUD) formatting & deduplication.

use greenlight_carplay::{CarPlayManeuverType, CarPlayRouteGuidance, CarPlayRouteState};
use mzd_protocol::{HalCommand, HudGuidanceSource};

fn clean_hud_road(raw: Option<&str>) -> Option<String> {
    let filtered: String = raw?.chars().filter(|c| !c.is_control()).collect();
    let trimmed = filtered.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Format a CarPlay route-guidance maneuver into the canonical string consumed by `mzdd`'s
/// `HalCommand::SetHudNav` handler (zero `mzd-protocol` ABI changes).
fn format_carplay_hud_maneuver(g: &CarPlayRouteGuidance) -> String {
    match g.maneuver_raw_code {
        Some(9) => return "OnRamp".to_string(),
        Some(15) => return "Ferry".to_string(),
        Some(16) => return "ExitFerry".to_string(),
        Some(24) => return "ArriveLeft".to_string(),
        Some(25) => return "ArriveRight".to_string(),
        _ => {}
    }

    let side = if g.driving_side_left == Some(true) {
        'L'
    } else {
        'R'
    };
    if let CarPlayManeuverType::RoundaboutExit { exit_number } = g.maneuver {
        if let Some(deg) = g.junction_exit_angle_deg {
            return format!("RoundaboutAngle:{side}:{deg}");
        }
        return format!("RoundaboutExit:{side}:{}", exit_number.max(1));
    }
    if g.junction_type == Some(1)
        && let Some(deg) = g.junction_exit_angle_deg
    {
        return format!("RoundaboutAngle:{side}:{deg}");
    }

    match g.maneuver {
        CarPlayManeuverType::NoTurn => "NoTurn",
        CarPlayManeuverType::Straight => "Straight",
        CarPlayManeuverType::SlightLeft => "SlightLeft",
        CarPlayManeuverType::Left => "Left",
        CarPlayManeuverType::SharpLeft => "SharpLeft",
        CarPlayManeuverType::SlightRight => "SlightRight",
        CarPlayManeuverType::Right => "Right",
        CarPlayManeuverType::SharpRight => "SharpRight",
        CarPlayManeuverType::UTurnLeft => "UTurnLeft",
        CarPlayManeuverType::UTurnRight => "UTurnRight",
        CarPlayManeuverType::RoundaboutExit { .. } => "RoundaboutExit:R:1",
        CarPlayManeuverType::MergeLeft => "MergeLeft",
        CarPlayManeuverType::MergeRight => "MergeRight",
        CarPlayManeuverType::KeepLeft => "KeepLeft",
        CarPlayManeuverType::KeepRight => "KeepRight",
        CarPlayManeuverType::OffRampLeft => "OffRampLeft",
        CarPlayManeuverType::OffRampRight => "OffRampRight",
        CarPlayManeuverType::Arrive => "Arrive",
        CarPlayManeuverType::ArriveLeft => "ArriveLeft",
        CarPlayManeuverType::ArriveRight => "ArriveRight",
        CarPlayManeuverType::OffRoute => "OffRoute",
    }
    .to_string()
}

/// Owned CarPlay HUD route-guidance deduplicator and clear-on-disconnect controller.
#[derive(Default)]
pub(super) struct CarPlayHudNavController {
    /// Last `(maneuver, distance_m, road, speed_limit_kph)` pushed via `HalCommand::SetHudNav`
    /// for CarPlay, used to deduplicate identical updates and suppress redundant `ClearHud`.
    last_sent: Option<(String, u32, Option<String>, Option<u16>)>,
    /// Last `(route_state, maneuver, road)` logged via `HUD_NAV_FWD` so distance ticks never spam.
    last_log_key: Option<(CarPlayRouteState, String, Option<String>)>,
}

impl CarPlayHudNavController {
    pub(super) fn clear_if_active(&mut self, reason: &str) -> Option<HalCommand> {
        if self.last_sent.take().is_some() {
            self.last_log_key = None;
            gl_log!("HUD_NAV_FWD: clear reason={reason}");
            Some(HalCommand::ClearHud {
                source: HudGuidanceSource::Carplay,
            })
        } else {
            None
        }
    }

    pub(super) fn on_route_guidance(&mut self, g: &CarPlayRouteGuidance) -> Option<HalCommand> {
        let (maneuver, distance_m, road) = match g.route_state {
            CarPlayRouteState::NotSet => return self.clear_if_active("not_set"),
            CarPlayRouteState::Cancelled => return self.clear_if_active("cancelled"),
            CarPlayRouteState::Paused => return self.clear_if_active("paused"),
            CarPlayRouteState::Rerouting
                if g.maneuver == CarPlayManeuverType::NoTurn
                    && g.distance_to_maneuver_m.is_none() =>
            {
                // Keep HUD quiet/unchanged while iOS recalculates instead of flashing 0 m NoTurn.
                return None;
            }
            CarPlayRouteState::Arrived => {
                let maneuver = if g.maneuver_raw_code == Some(24)
                    || g.maneuver == CarPlayManeuverType::ArriveLeft
                {
                    "ArriveLeft".to_string()
                } else if g.maneuver_raw_code == Some(25)
                    || g.maneuver == CarPlayManeuverType::ArriveRight
                {
                    "ArriveRight".to_string()
                } else {
                    "Arrive".to_string()
                };
                let road = clean_hud_road(g.destination_name.as_deref())
                    .or_else(|| clean_hud_road(g.road_name.as_deref()));
                (maneuver, g.distance_to_maneuver_m.unwrap_or(0), road)
            }
            CarPlayRouteState::Active | CarPlayRouteState::Rerouting => {
                let maneuver = format_carplay_hud_maneuver(g);
                let is_arriving =
                    matches!(maneuver.as_str(), "Arrive" | "ArriveLeft" | "ArriveRight");
                let road = clean_hud_road(g.road_name.as_deref())
                    .or_else(|| clean_hud_road(g.current_road_name.as_deref()))
                    .or_else(|| {
                        if is_arriving {
                            clean_hud_road(g.destination_name.as_deref())
                        } else {
                            None
                        }
                    });
                (maneuver, g.distance_to_maneuver_m.unwrap_or(0), road)
            }
        };

        let payload = (maneuver, distance_m, road, g.speed_limit_kph);
        if self.last_sent.as_ref() == Some(&payload) {
            return None;
        }
        let log_key = (g.route_state, payload.0.clone(), payload.2.clone());
        if self.last_log_key.as_ref() != Some(&log_key) {
            gl_log!(
                "HUD_NAV_FWD: state={:?} maneuver={} dist_m={} road={:?} speed_limit_kph={:?}",
                g.route_state,
                payload.0,
                payload.1,
                payload.2.as_deref().unwrap_or(""),
                payload.3,
            );
            self.last_log_key = Some(log_key);
        }
        let (maneuver, distance_m, road, speed_limit_kph) = payload.clone();
        self.last_sent = Some(payload);
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver,
            distance_m,
            road,
            speed_limit_kph,
        })
    }
}
