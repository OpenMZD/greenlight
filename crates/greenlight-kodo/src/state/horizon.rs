//! Typed Spatial Device Horizon (`HorizonState`) and Bluetooth pairing window
//! (`BtPairingSession`) state machines.
//!
//! Replaces overlapping `device_horizon_open`, `pairing_horizon_open`,
//! `pairing_origin_was_device_horizon`, `pairing_active`, `pairing_remaining_s`, and
//! `pairing_expired` fields so impossible combinations (such as `pairing_horizon_open &&
//! !device_horizon_open` or `pairing_active && pairing_expired`) are unrepresentable.

use super::{PAIRING_WINDOW_SECS, Screen};

/// Return target captured when opening in-place Bluetooth Pairing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PairingOrigin {
    #[default]
    Home,
    DeviceHorizon,
    Settings,
    SettingsCarPlayWifi,
}

impl PairingOrigin {
    #[inline]
    pub const fn from_screen_and_horizon(origin: Screen, from_device_horizon: bool) -> Self {
        if matches!(origin, Screen::Settings) {
            Self::Settings
        } else if from_device_horizon {
            Self::DeviceHorizon
        } else {
            Self::Home
        }
    }

    #[inline]
    pub const fn to_screen(self) -> Screen {
        match self {
            Self::Settings | Self::SettingsCarPlayWifi => Screen::Settings,
            Self::Home | Self::DeviceHorizon => Screen::Home,
        }
    }
}

/// Destination resolved when closing [`HorizonState::Pairing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingExitTarget {
    Settings,
    SettingsCarPlayWifi,
    DeviceHorizon,
    Home,
}

/// Visual state of Home Stop 0's Spatial Device Horizon & In-Place Pairing overlay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HorizonState {
    /// Home carousel is at the top level (`dive_s -> 0.0`, `pairing_morph_s -> 0.0`).
    #[default]
    Closed,
    /// Spatial Device Horizon is open below Home Stop 0 (`dive_s -> 1.0`, `pairing_morph_s -> 0.0`).
    Devices,
    /// Full-screen In-Place Bluetooth Pairing bloomed on the shared Curved Horizon
    /// (`dive_s -> 1.0`, `pairing_morph_s -> 1.0`).
    Pairing { origin: PairingOrigin },
}

impl HorizonState {
    #[inline]
    pub const fn is_device_horizon_open(self) -> bool {
        !matches!(self, Self::Closed)
    }

    #[inline]
    pub const fn is_pairing_open(self) -> bool {
        matches!(self, Self::Pairing { .. })
    }

    #[inline]
    pub fn open_devices(&mut self) {
        *self = Self::Devices;
    }

    #[inline]
    pub fn open_pairing(&mut self, origin: PairingOrigin) {
        *self = Self::Pairing { origin };
    }

    #[inline]
    pub fn close(&mut self) {
        *self = Self::Closed;
    }

    /// Commit a touch-drag dive gesture (`Closed <-> Devices`, never leaving Pairing wedged).
    #[inline]
    pub fn commit_device_dive(&mut self, open: bool) {
        *self = if open { Self::Devices } else { Self::Closed };
    }

    /// Exit `Pairing` back to its recorded [`PairingOrigin`], returning the target screen/layer.
    pub fn exit_pairing(&mut self, has_paired_devices: bool) -> PairingExitTarget {
        let origin = match *self {
            Self::Pairing { origin } => origin,
            Self::Closed | Self::Devices => PairingOrigin::Home,
        };
        match origin {
            PairingOrigin::Settings => {
                *self = Self::Closed;
                PairingExitTarget::Settings
            }
            PairingOrigin::SettingsCarPlayWifi => {
                *self = Self::Closed;
                PairingExitTarget::SettingsCarPlayWifi
            }
            PairingOrigin::DeviceHorizon if has_paired_devices => {
                *self = Self::Devices;
                PairingExitTarget::DeviceHorizon
            }
            PairingOrigin::Home | PairingOrigin::DeviceHorizon => {
                *self = Self::Closed;
                PairingExitTarget::Home
            }
        }
    }
}

/// Timed 120 s Bluetooth discoverability session state.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum BtPairingSession {
    /// Not actively discoverable and not showing an expired-window retry state.
    #[default]
    Idle,
    /// Discoverable window actively counting down (`0.0..=PAIRING_WINDOW_SECS`).
    Active { remaining_s: f32 },
    /// Timed 120 s window expired (offers 1-push restart).
    Expired,
}

impl BtPairingSession {
    #[inline]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active { .. })
    }

    #[inline]
    pub const fn is_expired(self) -> bool {
        matches!(self, Self::Expired)
    }

    #[inline]
    pub const fn remaining_s(self) -> f32 {
        match self {
            Self::Idle => PAIRING_WINDOW_SECS,
            Self::Active { remaining_s } => remaining_s,
            Self::Expired => 0.0,
        }
    }

    #[inline]
    pub fn start(&mut self) {
        *self = Self::Active {
            remaining_s: PAIRING_WINDOW_SECS,
        };
    }

    /// Reconcile against authoritative daemon `HalEvent::Bluetooth` discoverability updates.
    #[inline]
    pub fn sync_external(&mut self, active: bool, remaining_s: f32, expired: bool) {
        *self = if active {
            Self::Active {
                remaining_s: remaining_s.clamp(0.0, PAIRING_WINDOW_SECS),
            }
        } else if expired {
            Self::Expired
        } else {
            Self::Idle
        };
    }

    /// Advance the local countdown by `dt`. Returns `true` iff the window just expired.
    #[inline]
    pub fn tick(&mut self, dt: f32) -> bool {
        if let Self::Active { remaining_s } = self {
            *remaining_s = (*remaining_s - dt).max(0.0);
            if *remaining_s <= 0.0 {
                *self = Self::Expired;
                return true;
            }
        }
        false
    }

    /// Stop an active pairing session (returning `true` if `CancelBtPairing { expired: false }`
    /// must be emitted). Leaves `Expired` intact until explicitly cleared.
    #[inline]
    pub fn stop_if_active(&mut self) -> bool {
        if matches!(*self, Self::Active { .. }) {
            *self = Self::Idle;
            true
        } else {
            false
        }
    }

    /// Reset to `Idle` unconditionally without emitting a cancel action.
    #[inline]
    pub fn clear_silently(&mut self) {
        *self = Self::Idle;
    }
}

/// Visual hold mode active while a dismissed Pairing view smoothly animates out.
///
/// Decouples logical Bluetooth pairing teardown (`BtPairingSession::Idle` + 0 ms
/// `KodoAction::CancelBtPairing` for WL1285Q radio coex) from the ~250 ms visual
/// dismiss animation so the Pairing screen never snaps gray, vanishes `"Stop"`,
/// flashes Layer B (Device Horizon carousel), or flashes Home Stop 0 mid-transition.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum PairingDismissHold {
    /// No Pairing exit animation is in progress.
    #[default]
    None,
    /// Dismissing Home Pairing directly back to Home Stop 0:
    /// hold `pairing_morph_s = 1.0` while `dive_s` springs `1.0 -> 0.0` so Layer B
    /// never flashes mid-dismiss. Clears once `dive_s <= 0.01`.
    ToHome { session: BtPairingSession },
    /// Dismissing Home Pairing back into Spatial Device Horizon (`dive_s = 1.0`):
    /// keep Pairing visuals latched while `pairing_morph_s` springs `1.0 -> 0.0`.
    /// Clears once `pairing_morph_s <= 0.01`.
    ToDeviceHorizon { session: BtPairingSession },
    /// Dismissing Home Pairing across screens (e.g., returning to `Settings -> Phones`):
    /// hold `dive_s = 1.0` and `pairing_morph_s = 1.0` so the outgoing Home plane stays
    /// visually intact on the Pairing view while `home_w` dissolves `1.0 -> 0.0`.
    /// Clears once `home_w <= 0.01` (or immediately on Reverse / re-entering Home).
    CrossScreen { session: BtPairingSession },
    /// Dismissing `Screen::CarPlayStandby` (`StandbyMode::Pairing`) back to Home or Settings:
    /// keep Pairing visuals latched while `standby_w` dissolves `1.0 -> 0.0`.
    /// Clears once `standby_w <= 0.01`.
    FromStandby { session: BtPairingSession },
}

impl PairingDismissHold {
    #[inline]
    pub const fn latched_session(self) -> Option<BtPairingSession> {
        match self {
            Self::None => None,
            Self::ToHome { session }
            | Self::ToDeviceHorizon { session }
            | Self::CrossScreen { session }
            | Self::FromStandby { session } => Some(session),
        }
    }

    #[inline]
    pub const fn holds_pairing_morph(self) -> bool {
        matches!(self, Self::ToHome { .. } | Self::CrossScreen { .. })
    }

    #[inline]
    pub const fn holds_dive(self) -> bool {
        matches!(self, Self::CrossScreen { .. })
    }
}
