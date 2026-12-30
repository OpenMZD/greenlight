//! UI controls, settings row descriptors, media descriptors, and input primitive enums.

use mzd_protocol::VehicleSettingValue;

use super::super::data::{
    SettingCategoryId, SettingRowId, SliderFormat, StackStr, VehicleSettingsGroup,
};
use super::Screen;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsZone {
    Rail,
    Pane,
    Adjust,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSource {
    Fm,
    Usb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FmMode {
    Presets,
    FineTune,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioStream {
    Music,
    Nav,
    Phone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonePreset {
    Adaptive,
    Obsidian,
    Takumi,
}

/// Active mode of the Z=2 CarPlay Standby / First-Time Pairing screen (#28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandbyMode {
    /// Mode 1: 120 s timed Bluetooth discoverability & pairing instructions.
    Pairing,
    /// Mode 2: 1+ paired phones list + `"Pair New iPhone ›"` row.
    DeviceList,
    /// Mode 3: Calm amber hardware / Wi-Fi / MFi fault with `"Retry CarPlay"`.
    Fault,
}

/// Honest live status of CarPlay on Home Stop 0 and Top Bar (#28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarPlayLinkStatus {
    Connected,
    NoDevicesPaired,
    Connecting,
    WaitingForPhone,
    Fault,
}

/// Honest live state of the USB Audio drive (#29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbDriveState {
    Unplugged,
    MountedEmpty,
    Ready,
}

/// Authoritative active CarPlay transport and peer Bluetooth MAC mirrored from `greenlight-daemon`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CarPlaySessionIdentity {
    /// Transport/MAC unspecified (demo mode or callers that do not report transport).
    #[default]
    Unknown,
    /// Active session is wired USB CarPlay; never maps onto any Bluetooth paired device row.
    WiredUsb,
    /// Active session is wireless CarPlay, optionally identified by canonical Bluetooth MAC.
    Wireless { bt_mac: Option<StackStr<18>> },
}

/// Zero-allocation paired phone descriptor for Spatial Device Horizon & Settings -> Phones (#28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairedDeviceUi {
    pub name: StackStr<32>,
    pub connected: bool,
    pub connecting: bool,
}

impl PairedDeviceUi {
    pub fn new(name: &str, connected: bool, connecting: bool) -> Self {
        Self {
            name: StackStr::from_str_trunc(name),
            connected,
            connecting,
        }
    }
}

/// Zero-allocation text slot for Settings rows (const static or stack-buffered dynamic).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowText {
    Static(&'static str),
    Dynamic(StackStr<48>),
}

impl RowText {
    pub const fn from_static(s: &'static str) -> Self {
        Self::Static(s)
    }

    pub fn from_dynamic(s: &str) -> Self {
        Self::Dynamic(StackStr::from_str_trunc(s))
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Dynamic(s) => s.as_str(),
        }
    }
}

/// Action triggered when activating a `SettingKind::Action` row via Commander Push or 1-tap Touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsRowAction {
    OpenVehicleGroup(VehicleSettingsGroup),
    PairNewIphone,
    ConnectPairedDevice(usize),
    UsbKey,
    BootOptions,
    RebootToStock,
    ClearPairings,
    OpenWifiAndUpdates,
    OpenPhonesSettings,
    OpenDeveloperOptions,
    OpenDevHomeWifiSetup,
    DevUploadLogsNow,
    ToggleDevLiveSshDebug,
    OpenDevSshAuthWindow,
    DevForgetHomeWifi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardKey {
    CommanderPush,
    Back,
    Home,
    Nav,
    Music,
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TouchEventKind {
    Down,
    Move,
    Up,
    Cancel,
}

/// Saved native Greenlight screen & Home carousel stop restored by stateful Home-Hold / Favorites
/// toggle when returning from CarPlay without clobbering Settings subpage/row or Home stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CarPlayReturnTarget {
    pub screen: Screen,
    pub home_idx: usize,
}

impl Default for CarPlayReturnTarget {
    fn default() -> Self {
        Self {
            screen: Screen::Home,
            home_idx: 0,
        }
    }
}

/// Zero-allocation `Copy` payload mirroring `mzd_protocol::VehicleSettingValue` for `KodoAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KodoSettingValue {
    Bool(bool),
    Int(i32),
}

impl KodoSettingValue {
    pub const fn to_hal(self) -> VehicleSettingValue {
        match self {
            Self::Bool(b) => VehicleSettingValue::Bool(b),
            Self::Int(v) => VehicleSettingValue::Int(v),
        }
    }
}

/// Zero-allocation live broadcast RDS metadata overlay fed from UART5 RS-485 `jciTds` (#9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveRdsOverlay {
    pub freq_khz: u32,
    pub ps: StackStr<16>,
    pub pty: StackStr<24>,
    pub rt: StackStr<80>,
    pub stereo: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct HomeItemSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub default_main: &'static str,
    pub default_sub: &'static str,
    pub col_a: [f32; 3],
    pub col_b: [f32; 3],
}

#[derive(Debug, Clone, Copy)]
pub struct FmPreset {
    pub freq: f32,
    pub ps: &'static str,
    pub pty: &'static str,
    pub rt: &'static str,
    pub energy: f32,
    pub tempo: f32,
}

/// Zero-allocation USB track metadata (populated from real mounted USB files in live mode).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsbTrack {
    pub title: StackStr<48>,
    pub artist: StackStr<40>,
    pub album: StackStr<40>,
    pub fmt: StackStr<24>,
    pub dur_s: f32,
    pub pos_s: f32,
    pub energy: f32,
    pub tempo: f32,
}

impl UsbTrack {
    pub fn new(
        title: &str,
        artist: &str,
        album: &str,
        fmt: &str,
        dur_s: f32,
        pos_s: f32,
        energy: f32,
        tempo: f32,
    ) -> Self {
        Self {
            title: StackStr::from_str_trunc(title),
            artist: StackStr::from_str_trunc(artist),
            album: StackStr::from_str_trunc(album),
            fmt: StackStr::from_str_trunc(fmt),
            dur_s,
            pos_s,
            energy,
            tempo,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    Toggle {
        on: bool,
    },
    Slider {
        val: i32,
        step: i32,
        min: i32,
        max: i32,
        unit: &'static str,
        format: SliderFormat,
    },
    Cycle {
        options: &'static [&'static str],
        idx: usize,
    },
    Action {
        hint: RowText,
        action: SettingsRowAction,
    },
    Info {
        val: RowText,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct SettingRow {
    pub id: SettingRowId,
    pub label: RowText,
    pub kind: SettingKind,
}

impl SettingRow {
    pub fn label_str(&self) -> &str {
        self.label.as_str()
    }
}

#[derive(Debug, Clone)]
pub struct SettingCategory {
    pub id: SettingCategoryId,
    pub name: &'static str,
    pub rows: Vec<SettingRow>,
}
