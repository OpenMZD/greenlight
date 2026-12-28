// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared Layer-2 navigation HUD, resource-ownership, and display-wake types.

use serde::{Deserialize, Serialize};

/// Turn-by-turn navigation maneuver icon / instruction for Kodo Maps & ADD HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HudManeuver {
    Straight,
    SlightLeft,
    Left,
    SharpLeft,
    SlightRight,
    Right,
    SharpRight,
    UTurnLeft,
    UTurnRight,
    RoundaboutExit(u8),
    MergeLeft,
    MergeRight,
    KeepLeft,
    KeepRight,
    Arrive,
    OffRoute,
}

/// Guest-internal HUD guidance command emitted by offline Maps / CarPlay TBT mappers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HudCommand {
    SetNavGuidance {
        active: bool,
        maneuver: HudManeuver,
        distance_m: u32,
        road_name: Option<String>,
        speed_limit_kph: Option<u16>,
    },
    SetHudBrightness {
        percent: u8,
    },
    ClearHud,
}

/// Active owner of a CarPlay / Native shared automotive resource (Apple CarPlay Modes spec).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceOwner {
    #[default]
    Native,
    CarPlay,
}

/// Reason a dimmed/sleeping display woke back up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WakeReason {
    CommanderInput,
    TouchTap,
    ReverseGear,
    NavigationManeuver,
    TelephonyOrVoice,
    AudioControl,
    DaylightTransition,
    Manual,
}
