// SPDX-License-Identifier: GPL-3.0-or-later
//! Smart Physical Commander & Steering-Wheel Button Router (Issue #2).

use super::arbitrator::ModeArbitrator;
use super::types::{
    DEFAULT_LONG_PRESS_MS, Entity, HID_CONSUMER_PAGE, HID_TELEPHONY_PAGE, HID_USAGE_AC_BACK,
    HID_USAGE_AC_HOME, HID_USAGE_DROP_CALL, HID_USAGE_HOOK_SWITCH, HID_USAGE_PLAY_PAUSE,
    HID_USAGE_SCAN_NEXT_TRACK, HID_USAGE_SCAN_PREV_TRACK, HID_USAGE_VOICE_COMMAND,
};
use mzd_protocol::CarKey;
use serde::{Deserialize, Serialize};

/// User preference for Mazda Commander `Home` button behavior inside CarPlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommanderHomeMapping {
    /// Stock Mazda muscle memory (default): short press = CarPlay `AC Home` (`0x0223`),
    /// long press (~600 ms) = exit CarPlay to Greenlight Home.
    #[default]
    StockMazda,
    /// Legacy single-press: short press exits CarPlay straight to Greenlight Home.
    ShortExitsToGreenlight,
}

/// User preference for the Mazda Commander `Favorites ★` button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FavoritesMapping {
    /// 1-press instant toggle between CarPlay <-> Greenlight Home (zero hold required).
    #[default]
    ToggleCarPlayGreenlight,
    /// Open native FM / Favorites list.
    NativeFavorites,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonRouterConfig {
    pub home_mapping: CommanderHomeMapping,
    pub favorites_mapping: FavoritesMapping,
    pub long_press_ms: u64,
}

impl Default for ButtonRouterConfig {
    fn default() -> Self {
        Self {
            home_mapping: CommanderHomeMapping::StockMazda,
            favorites_mapping: FavoritesMapping::ToggleCarPlayGreenlight,
            long_press_ms: DEFAULT_LONG_PRESS_MS,
        }
    }
}

/// Apple CarPlay `requestUI` URLs (AirPlay `/command requestUI`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CarPlayUiUrl {
    /// CarPlay Home / Dashboard (`""`).
    Home,
    /// Currently playing CarPlay audio app (`"nowplaying:"`).
    NowPlaying,
    /// CarPlay Maps (`"maps:"`).
    Maps,
    /// CarPlay Phone app (`"mobilephone:"`).
    Phone,
    /// CarPlay Messages (`"sms:"`).
    Messages,
    /// Custom `requestUI` URL string.
    Custom(String),
}

impl CarPlayUiUrl {
    pub fn as_url_str(&self) -> &str {
        match self {
            Self::Home => "",
            Self::NowPlaying => "nowplaying:",
            Self::Maps => "maps:",
            Self::Phone => "mobilephone:",
            Self::Messages => "sms:",
            Self::Custom(s) => s.as_str(),
        }
    }
}

/// Exact CarPlay HID Consumer / Telephony / Knob actions forwarded to `greenlight-carplay-rx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CarPlayHidAction {
    /// Pulse Consumer Page `0x0C` / `AC Home` (`0x0223`): press then release.
    AcHomePulse,
    /// Hold or release Consumer Page `0x0C` / `AC Back` (`0x0224`).
    AcBack { pressed: bool },
    /// Pulse Consumer Page `0x0C` / `Voice Command` (`0x00CF`) to trigger Siri.
    SiriVoicePulse,
    /// Pulse Consumer Page `0x0C` / `Play/Pause` (`0x00CD`).
    PlayPausePulse,
    /// Pulse Consumer Page `0x0C` / `Scan Next Track` (`0x00B5`).
    NextTrackPulse,
    /// Pulse Consumer Page `0x0C` / `Scan Previous Track` (`0x00B6`).
    PrevTrackPulse,
    /// Pulse Telephony Page `0x0B` / `Hook Switch` (`0x0020`).
    CallAnswerPulse,
    /// Pulse Telephony Page `0x0B` / `Drop` (`0x0026`).
    CallHangupPulse,
}

impl CarPlayHidAction {
    /// Returns the `(usage_page, usage_id)` pair from the USB HID Usage Tables.
    pub const fn hid_usage(self) -> (u16, u16) {
        match self {
            Self::AcHomePulse => (HID_CONSUMER_PAGE, HID_USAGE_AC_HOME),
            Self::AcBack { .. } => (HID_CONSUMER_PAGE, HID_USAGE_AC_BACK),
            Self::SiriVoicePulse => (HID_CONSUMER_PAGE, HID_USAGE_VOICE_COMMAND),
            Self::PlayPausePulse => (HID_CONSUMER_PAGE, HID_USAGE_PLAY_PAUSE),
            Self::NextTrackPulse => (HID_CONSUMER_PAGE, HID_USAGE_SCAN_NEXT_TRACK),
            Self::PrevTrackPulse => (HID_CONSUMER_PAGE, HID_USAGE_SCAN_PREV_TRACK),
            Self::CallAnswerPulse => (HID_TELEPHONY_PAGE, HID_USAGE_HOOK_SWITCH),
            Self::CallHangupPulse => (HID_TELEPHONY_PAGE, HID_USAGE_DROP_CALL),
        }
    }
}

/// Native Greenlight OS UI destinations targeted by hardware buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeDestination {
    Home,
    Entertainment,
    Navigation,
    Favorites,
    Settings,
}

/// Output routing decision for a physical Mazda Commander / SWC button event.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum RouteAction {
    /// No action (e.g. key-up after long-press already fired, or CarPlay not connected).
    None,
    /// Blocked unconditionally by FMVSS 111 Reverse camera safety interlock.
    BlockedByReverse,
    /// Send a CarPlay HID report (`AC Home`, `AC Back`, Siri, media/telephony).
    CarPlayHid(CarPlayHidAction),
    /// Already in CarPlay — ask CarPlay to navigate to a specific UI URL.
    CarPlayRequestUi(CarPlayUiUrl),
    /// Focus CarPlay screen (`take screen = Controller`) and optionally deep-link via `requestUI`.
    EnterCarPlay {
        #[serde(skip_serializing_if = "Option::is_none")]
        request_ui: Option<CarPlayUiUrl>,
    },
    /// Focus native Greenlight OS screen (`take screen = Accessory`).
    EnterNative(NativeDestination),
    /// Stateful OS-switcher return from CarPlay (Long-Press Home / Favorites toggle):
    /// restores the exact saved native screen, Home stop, and Settings subpage/row.
    ToggleReturnToNative,
    /// Native Back action (pop Settings zone / return to Home / return to CarPlay per Kodo grammar).
    NativeBack,
}

/// Stateful physical button router distinguishing short press vs. 600 ms long press
/// on `CarKey::Home` and routing `Home`, `Music`, `Nav`, `Favorites`, `Back` using live
/// [`ModeArbitrator`] resource ownership.
#[derive(Debug, Clone)]
pub struct ButtonRouter {
    config: ButtonRouterConfig,
    home_down_at_ms: Option<u64>,
    home_long_fired: bool,
}

impl Default for ButtonRouter {
    fn default() -> Self {
        Self::new(ButtonRouterConfig::default())
    }
}

impl ButtonRouter {
    pub fn new(config: ButtonRouterConfig) -> Self {
        Self {
            config,
            home_down_at_ms: None,
            home_long_fired: false,
        }
    }

    pub fn config(&self) -> ButtonRouterConfig {
        self.config
    }

    pub fn set_config(&mut self, config: ButtonRouterConfig) {
        self.config = config;
    }

    /// Cancel any in-flight `CarKey::Home` press/hold state so key-up or long-press timer expiry
    /// cannot fire behind a modal overlay or lifecycle screen.
    pub fn cancel_pending_home(&mut self) {
        self.home_down_at_ms = None;
        self.home_long_fired = false;
    }

    /// Advances long-press timers; call periodically (~20–50 ms) while buttons may be held.
    /// Fires the `Home` long-press action as soon as `now_ms - home_down_at_ms >= long_press_ms`.
    pub fn tick(&mut self, now_ms: u64, modes: &ModeArbitrator) -> RouteAction {
        let Some(down_at) = self.home_down_at_ms else {
            return RouteAction::None;
        };
        if self.home_long_fired {
            return RouteAction::None;
        }
        if now_ms.saturating_sub(down_at) >= self.config.long_press_ms {
            self.home_long_fired = true;
            if modes.is_reverse_active() {
                return RouteAction::BlockedByReverse;
            }
            return self.resolve_home_long_press(modes);
        }
        RouteAction::None
    }

    /// Routes a physical button press/release event at monotonic `now_ms`.
    pub fn handle_button(
        &mut self,
        key: CarKey,
        pressed: bool,
        now_ms: u64,
        modes: &ModeArbitrator,
    ) -> RouteAction {
        // FMVSS 111 safety rule: never navigate away from Reverse camera via Commander keys.
        if modes.is_reverse_active() {
            if key == CarKey::Home {
                self.home_down_at_ms = None;
                self.home_long_fired = false;
            }
            return match key {
                CarKey::Home | CarKey::Music | CarKey::Nav | CarKey::Favorites | CarKey::Back => {
                    if pressed {
                        RouteAction::BlockedByReverse
                    } else {
                        RouteAction::None
                    }
                }
                _ => RouteAction::None,
            };
        }

        let in_carplay = modes.carplay_connected() && modes.screen_owner() == Entity::Controller;

        match key {
            CarKey::Home => {
                if pressed {
                    self.home_down_at_ms = Some(now_ms);
                    self.home_long_fired = false;
                    RouteAction::None
                } else {
                    let already_fired = self.home_long_fired;
                    self.home_long_fired = false;
                    let Some(down_at) = self.home_down_at_ms.take() else {
                        // Ignore orphan key-up (e.g., key-down occurred during Reverse lockout).
                        return RouteAction::None;
                    };
                    if already_fired {
                        return RouteAction::None;
                    }
                    let held_ms = now_ms.saturating_sub(down_at);
                    if held_ms >= self.config.long_press_ms {
                        self.resolve_home_long_press(modes)
                    } else {
                        self.resolve_home_short_press(modes)
                    }
                }
            }
            CarKey::Music => {
                if !pressed {
                    return RouteAction::None;
                }
                if in_carplay {
                    if modes.main_audio_owner() == Entity::Accessory {
                        RouteAction::EnterNative(NativeDestination::Entertainment)
                    } else {
                        RouteAction::CarPlayRequestUi(CarPlayUiUrl::NowPlaying)
                    }
                } else if modes.carplay_connected()
                    && modes.main_audio_owner() == Entity::Controller
                {
                    RouteAction::EnterCarPlay {
                        request_ui: Some(CarPlayUiUrl::NowPlaying),
                    }
                } else {
                    RouteAction::EnterNative(NativeDestination::Entertainment)
                }
            }
            CarKey::Nav => {
                if !pressed {
                    return RouteAction::None;
                }
                if in_carplay {
                    if modes.turn_by_turn_owner() == Some(Entity::Accessory) {
                        RouteAction::EnterNative(NativeDestination::Navigation)
                    } else {
                        RouteAction::CarPlayRequestUi(CarPlayUiUrl::Maps)
                    }
                } else if modes.carplay_connected()
                    && modes.turn_by_turn_owner() != Some(Entity::Accessory)
                {
                    // Outside CarPlay: CarPlay owns turnByTurn OR no native route is active
                    RouteAction::EnterCarPlay {
                        request_ui: Some(CarPlayUiUrl::Maps),
                    }
                } else {
                    RouteAction::EnterNative(NativeDestination::Navigation)
                }
            }
            CarKey::Favorites => {
                if !pressed {
                    return RouteAction::None;
                }
                match self.config.favorites_mapping {
                    FavoritesMapping::ToggleCarPlayGreenlight => {
                        if in_carplay {
                            RouteAction::ToggleReturnToNative
                        } else if modes.carplay_connected() {
                            RouteAction::EnterCarPlay { request_ui: None }
                        } else {
                            RouteAction::EnterNative(NativeDestination::Favorites)
                        }
                    }
                    FavoritesMapping::NativeFavorites => {
                        RouteAction::EnterNative(NativeDestination::Favorites)
                    }
                }
            }
            CarKey::Back => {
                if in_carplay {
                    RouteAction::CarPlayHid(CarPlayHidAction::AcBack { pressed })
                } else if pressed {
                    RouteAction::NativeBack
                } else {
                    RouteAction::None
                }
            }
            CarKey::SwcVoice if pressed && modes.carplay_connected() => {
                RouteAction::CarPlayHid(CarPlayHidAction::SiriVoicePulse)
            }
            CarKey::SwcTrackNext if pressed && modes.main_audio_owner() == Entity::Controller => {
                RouteAction::CarPlayHid(CarPlayHidAction::NextTrackPulse)
            }
            CarKey::SwcTrackPrev if pressed && modes.main_audio_owner() == Entity::Controller => {
                RouteAction::CarPlayHid(CarPlayHidAction::PrevTrackPulse)
            }
            CarKey::SwcCallAnswer if pressed && modes.carplay_connected() => {
                RouteAction::CarPlayHid(CarPlayHidAction::CallAnswerPulse)
            }
            CarKey::SwcCallHangup if pressed && modes.carplay_connected() => {
                RouteAction::CarPlayHid(CarPlayHidAction::CallHangupPulse)
            }
            _ => RouteAction::None,
        }
    }

    fn resolve_home_short_press(&self, modes: &ModeArbitrator) -> RouteAction {
        let in_carplay = modes.carplay_connected() && modes.screen_owner() == Entity::Controller;
        if in_carplay {
            match self.config.home_mapping {
                CommanderHomeMapping::StockMazda => {
                    RouteAction::CarPlayHid(CarPlayHidAction::AcHomePulse)
                }
                CommanderHomeMapping::ShortExitsToGreenlight => {
                    RouteAction::EnterNative(NativeDestination::Home)
                }
            }
        } else {
            RouteAction::EnterNative(NativeDestination::Home)
        }
    }

    fn resolve_home_long_press(&self, modes: &ModeArbitrator) -> RouteAction {
        let in_carplay = modes.carplay_connected() && modes.screen_owner() == Entity::Controller;
        if in_carplay {
            RouteAction::ToggleReturnToNative
        } else if modes.carplay_connected() {
            RouteAction::EnterCarPlay { request_ui: None }
        } else {
            RouteAction::None
        }
    }
}
