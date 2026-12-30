//! Public data types, inputs, actions, and domain-grouped frame snapshots for the Kodo state engine.

mod animation;
mod dev_options;
mod frame;
mod input_action;
mod lifecycle;
mod ui;

pub use animation::*;
pub use dev_options::*;
pub use frame::*;
pub use input_action::*;
pub use lifecycle::*;
pub use ui::*;

use greenlight_maps::HudManeuver;

use super::data::StackStr;

pub const MORPH_N: usize = 48;
pub use crate::layout::{
    SET_ROW_PITCH, SET_ROW_TOP, SET_VISIBLE_ROWS, STANDBY_ROW_PITCH, STANDBY_ROW_TOP,
    VOL_TOUCH_Y_BOT, VOL_TOUCH_Y_TOP,
};
pub const PAIRING_WINDOW_SECS: f32 = 120.0;
pub const MAX_PAIRED_DEVICES_UI: usize = 8;
/// Seconds before disconnected Home Stop 0 transitions `"Starting CarPlay…"` -> `"Waiting for iPhone"`.
pub const STANDBY_RECONNECT_HINT_SECS: f32 = 15.0;
/// Calm UI handoff hold (`10 s`) across BT ACL drop -> Wi-Fi CarPlay attach (or explicit user
/// `Connect`) so the paired phone row never strobes `Starting CarPlay… <-> Paired`.
pub const CONNECT_HANDOFF_HOLD_SECS: f32 = 10.0;
/// Extended UI handoff hold (`30 s`) after a brand-new Bluetooth pairing completes so iOS
/// `"Use CarPlay?"` consent prompts and initial Wi-Fi association never drop back to `"Paired"`
/// prematurely at `10 s`.
pub const FRESH_PAIR_HANDOFF_HOLD_SECS: f32 = 30.0;
/// Quiet first-boot removable-USB bottom notice copy (#55).
pub const FIRST_BOOT_USB_NOTICE: &str = "Greenlight ready — you can remove the USB drive";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    CarPlay,
    Home,
    Fm,
    Maps,
    Vehicle,
    Settings,
    CarPlayStandby,
    Reverse,
}

/// Active tab inside the native 3-tab Kodo Obsidian Vehicle app (`Screen::Vehicle`).
///
/// Ordered `i-ELOOP -> Maintenance -> Economy` (or `Maintenance -> Economy` on non-i-ELOOP trims)
/// so the two 3D vehicle tabs sit adjacent for continuous camera morphing while `Economy` fades
/// the 3D stage cleanly out of the way.
#[repr(u8)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum VehicleTab {
    #[default]
    IEloop = 0,
    Maintenance = 1,
    Economy = 2,
}

impl VehicleTab {
    pub const ALL: [Self; 3] = [Self::IEloop, Self::Maintenance, Self::Economy];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::IEloop,
            1 => Self::Maintenance,
            _ => Self::Economy,
        }
    }

    #[inline]
    pub const fn title(self) -> &'static str {
        match self {
            Self::IEloop => "i-ELOOP",
            Self::Maintenance => "Maintenance",
            Self::Economy => "Economy",
        }
    }

    /// Number of interactive items on this tab in summary view (`0`, `4`, or `2`).
    #[inline]
    pub const fn action_count(self) -> usize {
        match self {
            Self::IEloop => 0,
            Self::Maintenance => 4,
            Self::Economy => 2,
        }
    }
}

/// Commander focus zone inside `Screen::Vehicle` (exact mirror of `SettingsZone`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VehicleZone {
    #[default]
    Tabs,
    Actions,
}

/// Semantic visual tone for decoded Maintenance status readouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OilLevelTone {
    Muted,
    Good,
    Warn,
    Fault,
}

/// Offline Vector Map camera orientation mode (#24).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapOrientation {
    HeadingUp,
    NorthUp,
}

/// Zero-allocation turn-by-turn guidance UI state mirrored from `greenlight_maps::GuidanceState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapGuidanceUiState {
    Idle,
    Navigating,
    OffRoute,
    Arrived,
    YieldedToCarPlay,
}

/// Zero-allocation per-frame Offline Vector Maps snapshot exposed to `KodoRenderer` (#24).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapFrameState {
    pub pack_loaded: bool,
    pub pack_region: StackStr<48>,
    pub gps_valid: bool,
    pub panned: bool,
    pub recenter_w: f32,
    pub orientation: MapOrientation,
    pub camera_lat: f64,
    pub camera_lon: f64,
    pub camera_zoom_f32: f32,
    pub camera_heading_deg: f32,
    pub anchor_y_frac: f32,
    pub show_vehicle_cursor: bool,
    pub vehicle_screen_x: f32,
    pub vehicle_screen_y: f32,
    pub vehicle_rel_heading_deg: f32,
    pub scale_bar_px: f32,
    pub scale_bar_label: StackStr<16>,
    pub guidance_state: MapGuidanceUiState,
    pub maneuver: HudManeuver,
    pub distance_to_maneuver_m: u32,
    pub remaining_distance_m: u32,
    pub eta_seconds: u32,
    pub road_name: StackStr<48>,
    pub destination_name: StackStr<48>,
}

impl Default for MapFrameState {
    fn default() -> Self {
        Self {
            pack_loaded: false,
            pack_region: StackStr::new(),
            gps_valid: false,
            panned: false,
            recenter_w: 0.0,
            orientation: MapOrientation::HeadingUp,
            camera_lat: 0.0,
            camera_lon: 0.0,
            camera_zoom_f32: MAP_ZOOM_DEFAULT_OVERVIEW,
            camera_heading_deg: 0.0,
            anchor_y_frac: 0.50,
            show_vehicle_cursor: false,
            vehicle_screen_x: 400.0,
            vehicle_screen_y: 326.4,
            vehicle_rel_heading_deg: 0.0,
            scale_bar_px: 88.0,
            scale_bar_label: StackStr::from_str_trunc("0.2 mi"),
            guidance_state: MapGuidanceUiState::Idle,
            maneuver: HudManeuver::Straight,
            distance_to_maneuver_m: 0,
            remaining_distance_m: 0,
            eta_seconds: 0,
            road_name: StackStr::new(),
            destination_name: StackStr::new(),
        }
    }
}
