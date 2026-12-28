// SPDX-License-Identifier: GPL-3.0-or-later
//! CarPlay Turn-by-Turn route guidance -> Mazda HUD mapping and active phone-call MM:SS timer.

use greenlight_maps::{HudCommand, HudManeuver};
use serde::{Deserialize, Serialize};

/// Maximum sanitized road-name length forwarded to Mazda's pop-up HUD.
pub const MAX_HUD_ROAD_NAME_CHARS: usize = 48;
/// Maximum sanitized caller display-name length stored by `CallTimerTracker`.
pub const MAX_CALL_DISPLAY_NAME_CHARS: usize = 64;

// ── CarPlay Turn-by-Turn Route Guidance -> Mazda Pop-Up HUD (`car.hud`) ───────

/// Apple iAP2 `RouteGuidanceUpdate` route state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CarPlayRouteState {
    NotSet,
    Active,
    Rerouting,
    Arrived,
    Paused,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistanceUnits {
    Kilometers,
    Miles,
    Meters,
    Yards,
    Feet,
}

/// Apple iAP2 `RouteGuidanceManeuverUpdate` maneuver type subset mapped onto Mazda `car.hud`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CarPlayManeuverType {
    NoTurn,
    Straight,
    SlightLeft,
    Left,
    SharpLeft,
    SlightRight,
    Right,
    SharpRight,
    UTurnLeft,
    UTurnRight,
    RoundaboutExit { exit_number: u8 },
    MergeLeft,
    MergeRight,
    KeepLeft,
    KeepRight,
    OffRampLeft,
    OffRampRight,
    Arrive,
    ArriveLeft,
    ArriveRight,
    OffRoute,
}

impl CarPlayManeuverType {
    /// Decodes an Apple iAP2 `RouteGuidanceManeuverInformation` (`0x5202`) `ManeuverType` numeric
    /// code (`0..=53`, Apple iAP2 AIS specification).
    ///
    /// Codes `3 | 5 | 11 | 15 | 16 | 17 | 51` (straight/continue/ferry/generic) and unknown future
    /// codes default cleanly to [`Self::Straight`].
    pub fn from_iap2_code(code: u16, exit_number: Option<u8>) -> Self {
        match code {
            0 => Self::NoTurn,
            1 | 20 => Self::Left,
            2 | 21 => Self::Right,
            4 | 18 | 19 | 26 => Self::UTurnLeft,
            6 | 7 => Self::RoundaboutExit {
                exit_number: exit_number.unwrap_or(1).max(1),
            },
            8 | 22 => Self::OffRampLeft,
            9 | 53 => Self::MergeRight,
            10 | 12 | 27 => Self::Arrive,
            13 => Self::KeepLeft,
            14 => Self::KeepRight,
            23 => Self::OffRampRight,
            24 => Self::ArriveLeft,
            25 => Self::ArriveRight,
            28..=46 => Self::RoundaboutExit {
                exit_number: exit_number.unwrap_or((code - 27) as u8).max(1),
            },
            47 => Self::SharpLeft,
            48 => Self::SharpRight,
            49 => Self::SlightLeft,
            50 => Self::SlightRight,
            52 => Self::MergeLeft,
            _ => Self::Straight,
        }
    }

    /// Maps into the vehicle-agnostic `greenlight_hal::HudManeuver`.
    pub const fn to_hud_maneuver(self) -> HudManeuver {
        match self {
            Self::NoTurn | Self::Straight => HudManeuver::Straight,
            Self::SlightLeft | Self::OffRampLeft => HudManeuver::SlightLeft,
            Self::Left => HudManeuver::Left,
            Self::SharpLeft => HudManeuver::SharpLeft,
            Self::SlightRight | Self::OffRampRight => HudManeuver::SlightRight,
            Self::Right => HudManeuver::Right,
            Self::SharpRight => HudManeuver::SharpRight,
            Self::UTurnLeft => HudManeuver::UTurnLeft,
            Self::UTurnRight => HudManeuver::UTurnRight,
            Self::RoundaboutExit { exit_number } => HudManeuver::RoundaboutExit(exit_number),
            Self::MergeLeft => HudManeuver::MergeLeft,
            Self::MergeRight => HudManeuver::MergeRight,
            Self::KeepLeft => HudManeuver::KeepLeft,
            Self::KeepRight => HudManeuver::KeepRight,
            Self::Arrive | Self::ArriveLeft | Self::ArriveRight => HudManeuver::Arrive,
            Self::OffRoute => HudManeuver::OffRoute,
        }
    }
}

/// Combined iAP2 RouteGuidance + Maneuver payload sent over Continuity IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarPlayRouteGuidance {
    pub route_state: CarPlayRouteState,
    pub maneuver: CarPlayManeuverType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_to_maneuver_m: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_units: Option<DistanceUnits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub road_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_road_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_limit_kph: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maneuver_state: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driving_side_left: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub junction_type: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub junction_exit_angle_deg: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maneuver_raw_code: Option<u16>,
}

impl CarPlayRouteGuidance {
    /// Converts CarPlay turn-by-turn metadata into a Mazda pop-up HUD `HudCommand`.
    pub fn to_hud_command(&self) -> HudCommand {
        match self.route_state {
            CarPlayRouteState::NotSet
            | CarPlayRouteState::Cancelled
            | CarPlayRouteState::Paused => HudCommand::ClearHud,
            CarPlayRouteState::Rerouting => HudCommand::SetNavGuidance {
                active: true,
                maneuver: HudManeuver::OffRoute,
                distance_m: 0,
                road_name: sanitize_hud_text(self.current_road_name.as_deref()),
                speed_limit_kph: self.speed_limit_kph,
            },
            CarPlayRouteState::Arrived => HudCommand::SetNavGuidance {
                active: true,
                maneuver: HudManeuver::Arrive,
                distance_m: 0,
                road_name: sanitize_hud_text(
                    self.destination_name
                        .as_deref()
                        .or(self.road_name.as_deref()),
                ),
                speed_limit_kph: self.speed_limit_kph,
            },
            CarPlayRouteState::Active => HudCommand::SetNavGuidance {
                active: true,
                maneuver: self.maneuver.to_hud_maneuver(),
                distance_m: self.distance_to_maneuver_m.unwrap_or(0),
                road_name: sanitize_hud_text(self.road_name.as_deref()),
                speed_limit_kph: self.speed_limit_kph,
            },
        }
    }

    /// Issue #1 helper: returns `true` when an active upcoming maneuver falls within
    /// `wake_threshold_m` (or rerouting/arrived), signalling night screen-off to wake gently.
    pub fn should_wake_night_screen(&self, wake_threshold_m: u32) -> bool {
        match self.route_state {
            CarPlayRouteState::Active => self
                .distance_to_maneuver_m
                .is_some_and(|d| d <= wake_threshold_m),
            CarPlayRouteState::Rerouting | CarPlayRouteState::Arrived => true,
            CarPlayRouteState::NotSet
            | CarPlayRouteState::Paused
            | CarPlayRouteState::Cancelled => false,
        }
    }
}

fn sanitize_bounded_text(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let filtered: String = raw?.chars().filter(|c| !c.is_control()).collect();
    let trimmed = filtered.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed.chars().take(max_chars).collect();
    if clean.is_empty() { None } else { Some(clean) }
}

fn sanitize_hud_text(raw: Option<&str>) -> Option<String> {
    sanitize_bounded_text(raw, MAX_HUD_ROAD_NAME_CHARS)
}

// ── Active Phone-Call State & Monotonic MM:SS Timer for Kodo (400, 34) ────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    #[default]
    Idle,
    Dialing,
    Incoming,
    Active,
    Holding,
    Disconnecting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// CarPlay telephony status payload sent over Continuity IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarPlayCallState {
    pub status: CallStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Monotonic millisecond timestamp when the call entered `CallStatus::Active`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_mono_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<CallDirection>,
    #[serde(default)]
    pub muted: bool,
}

/// Formats elapsed call seconds as `M:SS` / `MM:SS` for Kodo's `(400, 34)` top-bar mid-call timer.
pub fn format_call_duration_mm_ss(elapsed_secs: u32) -> String {
    let mins = elapsed_secs / 60;
    let secs = elapsed_secs % 60;
    format!("{mins}:{secs:02}")
}

/// Tracks active CarPlay call state and monotonic start timestamp cleanly across updates.
#[derive(Debug, Clone, Default)]
pub struct CallTimerTracker {
    status: CallStatus,
    call_uuid: Option<String>,
    display_name: Option<String>,
    started_mono_ms: Option<u64>,
    muted: bool,
}

impl CallTimerTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> CallStatus {
        self.status
    }

    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn started_mono_ms(&self) -> Option<u64> {
        self.started_mono_ms
    }

    /// Returns `true` whenever a phone call holds `phoneCall` audio/screen borrow.
    pub fn is_in_call(&self) -> bool {
        matches!(
            self.status,
            CallStatus::Dialing | CallStatus::Incoming | CallStatus::Active | CallStatus::Holding
        )
    }

    /// Updates call state from Continuity IPC at local monotonic timestamp `now_mono_ms`.
    pub fn update(&mut self, state: &CarPlayCallState, now_mono_ms: u64) {
        let uuid_changed = match (&self.call_uuid, &state.call_uuid) {
            (Some(old), Some(new)) => old != new,
            (None, Some(_)) => self.is_in_call(),
            _ => false,
        };
        let returning_to_ringing = matches!(self.status, CallStatus::Active | CallStatus::Holding)
            && matches!(state.status, CallStatus::Dialing | CallStatus::Incoming);
        let starting_from_idle =
            matches!(self.status, CallStatus::Idle | CallStatus::Disconnecting)
                && !matches!(state.status, CallStatus::Idle | CallStatus::Disconnecting);
        let is_new_call = uuid_changed || returning_to_ringing || starting_from_idle;

        self.status = state.status;

        match state.status {
            CallStatus::Idle | CallStatus::Disconnecting => {
                self.call_uuid = None;
                self.display_name = None;
                self.started_mono_ms = None;
                self.muted = false;
            }
            CallStatus::Dialing | CallStatus::Incoming => {
                self.muted = state.muted;
                if is_new_call {
                    self.started_mono_ms = None;
                    self.display_name = None;
                    self.call_uuid = state.call_uuid.clone();
                } else if state.call_uuid.is_some() {
                    self.call_uuid = state.call_uuid.clone();
                }
                if let Some(clean_name) = sanitize_bounded_text(
                    state.display_name.as_deref(),
                    MAX_CALL_DISPLAY_NAME_CHARS,
                ) {
                    self.display_name = Some(clean_name);
                }
            }
            CallStatus::Active | CallStatus::Holding => {
                self.muted = state.muted;
                if is_new_call {
                    self.started_mono_ms = None;
                    self.display_name = None;
                    self.call_uuid = state.call_uuid.clone();
                } else if state.call_uuid.is_some() {
                    self.call_uuid = state.call_uuid.clone();
                }
                if let Some(clean_name) = sanitize_bounded_text(
                    state.display_name.as_deref(),
                    MAX_CALL_DISPLAY_NAME_CHARS,
                ) {
                    self.display_name = Some(clean_name);
                }
                if let Some(explicit_start) = state.started_mono_ms {
                    self.started_mono_ms = Some(explicit_start);
                } else if self.started_mono_ms.is_none() {
                    self.started_mono_ms = Some(now_mono_ms);
                }
            }
        }
    }

    /// Clears call state (e.g. on CarPlay disconnect).
    pub fn clear(&mut self) {
        self.status = CallStatus::Idle;
        self.call_uuid = None;
        self.display_name = None;
        self.started_mono_ms = None;
        self.muted = false;
    }

    /// Elapsed seconds for Kodo's `KodoFrameState.active_call_secs` (`None` unless Active/Holding).
    pub fn elapsed_secs(&self, now_mono_ms: u64) -> Option<u32> {
        if !matches!(self.status, CallStatus::Active | CallStatus::Holding) {
            return None;
        }
        let start = self.started_mono_ms?;
        let secs = now_mono_ms.saturating_sub(start) / 1_000;
        Some(u32::try_from(secs).unwrap_or(u32::MAX))
    }

    /// Formatted `M:SS` / `MM:SS` duration string for Kodo's centered `(400, 34)` top-bar timer.
    pub fn format_mm_ss(&self, now_mono_ms: u64) -> Option<String> {
        self.elapsed_secs(now_mono_ms)
            .map(format_call_duration_mm_ss)
    }
}
