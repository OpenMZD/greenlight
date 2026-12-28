// SPDX-License-Identifier: GPL-3.0-or-later
//! Core Apple CarPlay Modes wire types, USB HID usage constants, and arbitration side effects.

use serde::{Deserialize, Serialize};

/// Default long-press threshold for the Mazda Commander `Home` button (~600 ms, Issue #2).
pub const DEFAULT_LONG_PRESS_MS: u64 = 600;

// ── USB HID Usage Page & Usage Constants (Apple CarPlay HID Specification) ────

/// USB HID Consumer Usage Page (`0x000C`).
pub const HID_CONSUMER_PAGE: u16 = 0x000C;
/// Apple CarPlay Home (`AC Home` — toggles App Grid <-> Dashboard inside CarPlay).
pub const HID_USAGE_AC_HOME: u16 = 0x0223;
/// Apple CarPlay Back (`AC Back`).
pub const HID_USAGE_AC_BACK: u16 = 0x0224;
/// Media next track (`Scan Next Track`).
pub const HID_USAGE_SCAN_NEXT_TRACK: u16 = 0x00B5;
/// Media previous track (`Scan Previous Track`).
pub const HID_USAGE_SCAN_PREV_TRACK: u16 = 0x00B6;
/// Media play/pause (`Play/Pause`).
pub const HID_USAGE_PLAY_PAUSE: u16 = 0x00CD;
/// Siri / Voice recognition (`Voice Command`).
pub const HID_USAGE_VOICE_COMMAND: u16 = 0x00CF;

/// USB HID Telephony Device Usage Page (`0x000B`).
pub const HID_TELEPHONY_PAGE: u16 = 0x000B;
/// Answer / active call hook switch (`Hook Switch`).
pub const HID_USAGE_HOOK_SWITCH: u16 = 0x0020;
/// Reject / end call (`Drop`).
pub const HID_USAGE_DROP_CALL: u16 = 0x0026;

// ── Core CarPlay Modes & Resource Types ───────────────────────────────────────

/// Owner of a CarPlay resource or application state (Apple CarPlay Modes terminology).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Entity {
    /// Apple iPhone / CarPlay controller.
    Controller,
    /// Mazda CMU / Greenlight OS native accessory.
    Accessory,
}

/// Transferable CarPlay hardware resources (`screen`, `mainAudio`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResourceKind {
    Screen,
    MainAudio,
}

/// Exclusive CarPlay application states (`turnByTurn`, `phoneCall`, `speech`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppStateKind {
    TurnByTurn,
    PhoneCall,
    Speech,
}

/// Speech recognition / TTS sub-state for the `speech` app state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpeechMode {
    Speaking,
    Recognizing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpeechState {
    pub entity: Entity,
    pub mode: SpeechMode,
}

/// Apple CarPlay `/modes` transfer semantic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModeTransferType {
    /// Permanent transfer: replaces the base owner (last-started wins).
    Take,
    /// Transient borrow: temporarily overrides effective owner until [`ModeTransferType::Unborrow`].
    Borrow,
    /// Releases a prior transient borrow, restoring the next-highest borrow or permanent owner.
    Unborrow,
}

/// Apple CarPlay resource take/unborrow constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResourceConstraint {
    Anytime,
    UserInitiated,
    Never,
}

/// Semantic reason for a transient resource borrow, carrying a deterministic priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BorrowReason {
    /// FMVSS 111 backup camera (priority 100 — unconditional top safety priority).
    ReverseCamera,
    /// Active / incoming phone call (priority 70).
    PhoneCall,
    /// Siri / native voice assistant (priority 60).
    Speech,
    /// Transient turn-by-turn maneuver alert / duck (priority 40).
    NavPrompt,
    /// General temporary overlay or chime (priority 20).
    TransientUi,
}

impl BorrowReason {
    /// Numeric priority (higher wins when overlapping borrows contend for the same resource).
    pub const fn priority(self) -> u8 {
        match self {
            Self::ReverseCamera => 100,
            Self::PhoneCall => 70,
            Self::Speech => 60,
            Self::NavPrompt => 40,
            Self::TransientUi => 20,
        }
    }
}

/// Active transient borrow entry stored in a resource's borrow stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorrowEntry {
    pub entity: Entity,
    pub reason: BorrowReason,
    pub seq: u64,
}

/// Wire request representing an Apple CarPlay `/command changeModes` transition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeChangeRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<ResourceTransfer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_audio: Option<ResourceTransfer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_by_turn: Option<Option<Entity>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone_call: Option<Option<Entity>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speech: Option<Option<SpeechState>>,
}

/// Single resource transfer clause inside [`ModeChangeRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTransfer {
    pub transfer: ModeTransferType,
    pub entity: Entity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<BorrowReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub take_constraint: Option<ResourceConstraint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borrow_constraint: Option<ResourceConstraint>,
}

/// Immutable snapshot of all 5 CarPlay mode domains for IPC sync and UI inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeStateSnapshot {
    pub carplay_connected: bool,
    pub screen_owner: Entity,
    pub screen_permanent_owner: Entity,
    pub screen_borrowed: bool,
    pub main_audio_owner: Entity,
    pub main_audio_permanent_owner: Entity,
    pub main_audio_borrowed: bool,
    pub turn_by_turn: Option<Entity>,
    pub phone_call: Option<Entity>,
    pub speech: Option<SpeechState>,
    pub reverse_active: bool,
}

/// Side-effect directives emitted by [`super::ModeArbitrator`] for `greenlightd` & `cprxd`.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModeEffect {
    /// Switch compositor primary plane to CarPlay video stream.
    FocusCarPlayScreen,
    /// Request an immediate H.264 IDR keyframe from CarPlay so CODA960 renders cleanly.
    RequestCarPlayKeyframe,
    /// Switch compositor plane to native Greenlight UI (not Reverse).
    ShowNativeScreen,
    /// FMVSS 111 unconditional backup camera activation (0 ms cut).
    ShowReverseCamera,
    /// CarPlay disconnected while showing CarPlay — return cleanly to native Home.
    ReturnToNativeHome,
    /// Permanently stop native FM/USB playback (`mainAudio` taken by CarPlay).
    StopNativeAudio,
    /// Transiently pause/duck native FM/USB playback (`mainAudio` borrowed by Call/Siri).
    PauseNativeAudio,
    /// Resume previously paused native FM/USB playback after transient borrow ends.
    ResumeNativeAudio,
    /// Cancel native OSM navigation route because CarPlay took `turnByTurn`.
    CancelNativeNavigation,
    /// Clear pop-up HUD guidance (CarPlay route ended or CarPlay disconnected).
    ClearHudGuidance,
    /// Clear active call timer state (CarPlay disconnected during call).
    ClearActiveCall,
    /// Forward an Apple CarPlay `/command changeModes` update to `greenlight-carplay-rx`.
    SendModeChange(ModeChangeRequest),
}
