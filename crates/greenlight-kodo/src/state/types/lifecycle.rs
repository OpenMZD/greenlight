//! Zero-SD dual-boot, vehicle safety interlock, USB OS bundle, and confirmation modal types.

use mzd_protocol::MaintenanceAction;

use super::super::data::StackStr;
use super::super::vehicle::MaintenanceServiceId;
use super::super::warnings::WarningId;
use super::dev_options::DevSshAuthPromptUi;

/// Persistent storage backing reported in `Settings -> System -> Storage` (#54, #55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageMode {
    /// Zero-SD atomic A/B persistence on internal `mmcblk0boot1`.
    InternalPersistent,
    /// Optional SD card `GL_DATA` mounted.
    SdCardGlData,
    /// On-demand FAT32 Live-USB persistence (unmounted between atomic write bursts).
    LiveUsbPersistent,
    /// Volatile RAM-only fallback (bench/sim/unmounted).
    RamOnly,
}

impl StorageMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::InternalPersistent => "Internal · Persistent",
            Self::SdCardGlData => "SD Card · GL_DATA",
            Self::LiveUsbPersistent => "Live USB · Persistent",
            Self::RamOnly => "Temporary · RAM Only",
        }
    }
}

/// Classification of a verified Ed25519 Greenlight USB Key (#54, #55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbKeyKind {
    /// Verified newer version available -> `"Update Greenlight"` / `"vX.Y · USB ›"`.
    Update,
    /// Verified same/reinstall package -> `"Reinstall from USB"`.
    Reinstall,
}

/// Zero-allocation verified Ed25519 USB Key descriptor (unsigned audio sticks remain `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedUsbKeyUi {
    pub kind: UsbKeyKind,
    pub version: StackStr<16>,
    /// True only when the USB Key was freshly inserted after boot (never auto-pops on Boot #1).
    pub inserted_after_boot: bool,
}

impl VerifiedUsbKeyUi {
    pub fn new(kind: UsbKeyKind, version: &str, inserted_after_boot: bool) -> Self {
        Self {
            kind,
            version: StackStr::from_str_trunc(version),
            inserted_after_boot,
        }
    }
}

/// Fail-closed vehicle safety interlock block reason shared with Track 3 (#54, #55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterlockBlockReason {
    ReverseEngaged,
    VehicleMoving,
    NotParked,
    VipTelemetryStale,
    AccOff,
    LowBattery,
    BackupUnverified,
    Busy,
}

impl InterlockBlockReason {
    /// Short right-aligned disabled row badge in `Settings -> System` (`0.46` alpha, no chevron).
    pub const fn row_badge(self) -> &'static str {
        match self {
            Self::ReverseEngaged
            | Self::VehicleMoving
            | Self::NotParked
            | Self::VipTelemetryStale => "Park Required",
            Self::AccOff => "Ignition Required",
            Self::LowBattery => "Low Battery",
            Self::BackupUnverified => "Backup Missing",
            Self::Busy => "Busy",
        }
    }

    /// Concise 3.0 s bottom notice when driver taps a blocked row.
    pub const fn notice_text(self, op: LifecycleOpKind) -> &'static str {
        match self {
            Self::ReverseEngaged
            | Self::VehicleMoving
            | Self::NotParked
            | Self::VipTelemetryStale => match op {
                LifecycleOpKind::UsbUpdate => "Shift to Park to Update",
                LifecycleOpKind::RebootToStock => "Shift to Park to Reboot",
                LifecycleOpKind::BootOptions => "Shift to Park for Boot Options",
                LifecycleOpKind::Uninstall => "Shift to Park to Restore Factory",
            },
            Self::AccOff => "Turn ignition ON to continue",
            Self::LowBattery => "Start engine to continue",
            Self::BackupUnverified => "Use USB Installer",
            Self::Busy => "Operation already in progress",
        }
    }

    /// Concise Step-3 fail-closed cancel screen subtitle.
    pub const fn failed_subtext(self) -> &'static str {
        match self {
            Self::ReverseEngaged | Self::VehicleMoving | Self::NotParked => {
                "Safety check tripped · Try again when parked"
            }
            Self::VipTelemetryStale => "Vehicle status unavailable · Try again when parked",
            Self::AccOff => "Ignition turned off · Try again with ignition on",
            Self::LowBattery => "Battery below 11.8 V · Start engine to continue",
            Self::BackupUnverified => "Factory backup missing · Use USB Installer",
            Self::Busy => "Another system operation is active · Try again shortly",
        }
    }
}

/// System lifecycle operation using the pure-obsidian Step-3 progress/complete/failed screen (#55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleOpKind {
    RebootToStock,
    BootOptions,
    Uninstall,
    UsbUpdate,
}

/// Unified Step-3 pure-obsidian lifecycle operation state shared with Track 3 (#54, #55).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LifecycleOpState {
    #[default]
    Idle,
    InProgress {
        op: LifecycleOpKind,
        progress_pct: Option<u8>,
    },
    Complete {
        op: LifecycleOpKind,
    },
    Failed {
        op: LifecycleOpKind,
        reason: Option<InterlockBlockReason>,
        detail: StackStr<64>,
    },
}

/// Vehicle motion & park-safety interlock snapshot embedded in [`SystemLifecycleUiState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VehicleInterlockState {
    /// True when vehicle is safely parked (fail-closed false when moving or VIP telemetry stale).
    pub parked: bool,
    /// Vehicle speed in tenths of km/h (`0` = stationary).
    pub speed_kph_x10: u16,
    /// Highest-priority active vehicle safety interlock block, if any.
    pub block: Option<InterlockBlockReason>,
}

impl Default for VehicleInterlockState {
    fn default() -> Self {
        Self::parked()
    }
}

impl VehicleInterlockState {
    /// Parked, stationary, zero interlocks (bench/sim/test default).
    pub const fn parked() -> Self {
        Self {
            parked: true,
            speed_kph_x10: 0,
            block: None,
        }
    }

    /// Fail-closed startup state until live VIP telemetry confirms Park.
    pub const fn fail_closed() -> Self {
        Self {
            parked: false,
            speed_kph_x10: 0,
            block: Some(InterlockBlockReason::VipTelemetryStale),
        }
    }

    /// True when vehicle is moving or not parked (silences passive USB Key prompts & gates actions).
    pub const fn is_moving_or_unparked(&self) -> bool {
        !self.parked || self.speed_kph_x10 > 0
    }
}

/// Complete zero-allocation `Copy` Zero-SD dual-boot, uninstall & USB Key state snapshot (#54, #55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemLifecycleUiState {
    pub storage_mode: StorageMode,
    /// True when an optional SD card is present in the Mazda CMU SD slot.
    pub sd_card_present: bool,
    /// True on internal Zero-SD Direct-IBC installs.
    pub direct_ibc_installed: bool,
    /// True when booted from a live USB stick in RAM-only Try mode (`MzdFlags::LIVE_USB`, bit 21).
    pub live_usb_try: bool,
    /// True on first boot after USB install while installer USB stick remains plugged in.
    pub first_boot_usb_notice: bool,
    /// Vehicle motion & fail-closed safety interlock state.
    pub safety: VehicleInterlockState,
    /// Present strictly for verified Ed25519 Greenlight USB Keys (`None` for audio/unsigned USB).
    pub usb_key: Option<VerifiedUsbKeyUi>,
    /// Step-3 pure-obsidian progress, completion, or fail-closed cancel screen state.
    pub op_state: LifecycleOpState,
}

/// Bench/sim/test default (`safety.parked = true`, `RamOnly`, `sd_card_present = true`,
/// `direct_ibc_installed = false`). Production daemon startup (`#54`) MUST initialize from
/// [`SystemLifecycleUiState::fail_closed`] until live VIP telemetry confirms Park.
impl Default for SystemLifecycleUiState {
    fn default() -> Self {
        Self {
            storage_mode: StorageMode::RamOnly,
            sd_card_present: true,
            direct_ibc_installed: false,
            live_usb_try: false,
            first_boot_usb_notice: false,
            safety: VehicleInterlockState::parked(),
            usb_key: None,
            op_state: LifecycleOpState::Idle,
        }
    }
}

impl SystemLifecycleUiState {
    /// Fail-closed automotive startup state: treats vehicle as unparked with
    /// [`InterlockBlockReason::VipTelemetryStale`] until Track 3 (`#54`) confirms live VIP telemetry.
    pub const fn fail_closed() -> Self {
        Self {
            storage_mode: StorageMode::RamOnly,
            sd_card_present: false,
            direct_ibc_installed: false,
            live_usb_try: false,
            first_boot_usb_notice: false,
            safety: VehicleInterlockState::fail_closed(),
            usb_key: None,
            op_state: LifecycleOpState::Idle,
        }
    }

    /// True when vehicle is moving or not parked (silences passive USB Key prompts & gates actions).
    pub const fn is_moving_or_unparked(&self) -> bool {
        self.safety.is_moving_or_unparked()
    }
}

/// Split `(raw_name, raw_version)` into clean `(display_name, inline_version)` parts:
/// - Empty name falls back to `"<unnamed>"`.
/// - When `raw_version` is non-empty and `raw_name` already ends with `" <raw_version>"` (or equals
///   `raw_version`), avoids duplicating the version string.
/// - When `raw_version` is empty and `raw_name` ends with a trailing version token (`" <digit...>"`
///   or `" v<digit...>"`, matching `mzd-boot`), splits it into `inline_version` for subtle styling.
pub fn split_os_name_version<'a>(raw_name: &'a str, raw_version: &'a str) -> (&'a str, &'a str) {
    let name = raw_name.trim();
    let ver = raw_version.trim();
    if name.is_empty() {
        return ("<unnamed>", ver);
    }
    if !ver.is_empty() {
        if name == ver {
            return (name, "");
        }
        if let Some(stripped) = name.strip_suffix(ver) {
            let trimmed = stripped.trim_end();
            if !trimmed.is_empty() && stripped.len() > trimmed.len() {
                return (trimmed, ver);
            }
        }
        return (name, ver);
    }
    if let Some((head, tail)) = name.rsplit_once(' ') {
        let head = head.trim_end();
        let bytes = tail.as_bytes();
        let looks_like_ver = !bytes.is_empty()
            && (bytes[0].is_ascii_digit()
                || (bytes.len() >= 2 && bytes[0] == b'v' && bytes[1].is_ascii_digit()));
        if !head.is_empty() && looks_like_ver {
            return (head, tail);
        }
    }
    (name, "")
}

/// Zero-allocation verified USB OS bundle descriptor from `EvtUsbBundleReady` (`0x0015`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsbOsBundleUi {
    /// Human-readable combined label (`"<Name> <Version>"`, `"<Name>"`, or `"<unnamed>"`).
    pub label: StackStr<48>,
    /// Short OS display name (`"<Name>"` or `"<unnamed>"`).
    pub name: StackStr<32>,
    /// Optional subtle inline version (`""` when omitted).
    pub version: StackStr<24>,
    /// Stable bundle identity (SHA-256 or path+label fallback) so dismissing one stick stays
    /// dismissed until unplugged (`present == false`) or swapped for a distinct bundle.
    pub fingerprint: StackStr<64>,
    /// True when permanent eMMC installation (`Install` action) is supported by this bundle.
    pub can_install: bool,
}

impl UsbOsBundleUi {
    pub fn new(raw_name: &str, raw_version: &str, fingerprint: &str, can_install: bool) -> Self {
        let (safe_name, safe_ver) = split_os_name_version(raw_name, raw_version);
        let mut label = StackStr::<48>::from_str_trunc(safe_name);
        if !safe_ver.is_empty() {
            use core::fmt::Write as _;
            let _ = write!(label, " ");
            for ch in safe_ver.chars() {
                let mut tmp = [0u8; 4];
                if label.write_str(ch.encode_utf8(&mut tmp)).is_err() {
                    break;
                }
            }
        }
        let fp_trim = fingerprint.trim();
        let safe_fp = if fp_trim.is_empty() {
            label.as_str()
        } else {
            fp_trim
        };
        Self {
            label,
            name: StackStr::from_str_trunc(safe_name),
            version: StackStr::from_str_trunc(safe_ver),
            fingerprint: StackStr::from_str_trunc(safe_fp),
            can_install,
        }
    }
}

/// Reusable Zero-Box Focus Confirmation Overlay (`#28`, `#29`).
/// Always preempted unconditionally at 0 ms by FMVSS 111 Reverse!
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmKind {
    /// 6-digit Bluetooth SSP numeric comparison (`"482  910"`). Default focus: Right (`"Pair"`).
    SspPasskey {
        passkey: u32,
        device_name: StackStr<32>,
    },
    /// One-shot safety confirmation for `Return to Mazda Connect` (Live-USB) / `Reboot to Stock Mazda`. Default focus: Left (`"Cancel"`).
    RebootToStock,
    /// 2-step safety confirmation for `Clear All Pairings`. Default focus: Left (`"Cancel"`).
    ClearPairings,
    /// Calm parked passive USB Key prompt (`[Not Now] · Update` or `[Dismiss] · System`, default Left).
    UsbKeyPrompt {
        kind: UsbKeyKind,
        version: StackStr<16>,
    },
    /// Explicit confirmation when activating `Update Greenlight` / `Reinstall from USB` in System.
    UsbUpdateConfirm {
        kind: UsbKeyKind,
        version: StackStr<16>,
    },
    /// Native single-screen Kodo USB modal (`GUEST_CAP_BOOT_UI` + `EvtUsbBundleReady`, `0x0015`).
    UsbOsBundlePrompt { bundle: UsbOsBundleUi },
    /// Parked-only confirmation for Vehicle Economy / Maintenance resets (`CmdMaintenanceAction`).
    MaintenanceReset {
        action: MaintenanceAction,
        service: Option<MaintenanceServiceId>,
        title: &'static str,
        detail: &'static str,
    },
    /// Rising-edge Critical vehicle warning takeover (Pass-3 Z-depth optical-zoom modal).
    /// Actions: `OK` (focused default, idx 0) · `Details` (idx 1).
    CriticalWarning { id: WarningId },
    /// Pre-enable explanation modal when turning `Settings -> Display -> Auto Screen-Off`
    /// from `Off` to an active timeout. Actions: `Cancel` (default, idx 0), `Enable` (idx 1).
    AutoScreenOffInfo { pending_idx: usize },
    /// Destructive 2-step confirmation for `Settings -> Developer Options -> Forget Home Wi-Fi`.
    /// Actions: `Cancel` (default, idx 0), `Forget` (idx 1, crimson).
    ForgetHomeWifi,
    /// Parked-only ADB-style SSH Key or OpenSSH CA approval prompt.
    /// Actions: `Deny` (default, idx 0), `Allow Once` (idx 1), `Always Allow` / `Trust This CA` (idx 2).
    ApproveSshKey(DevSshAuthPromptUi),
}

impl ConfirmKind {
    /// Number of vertical action stops rendered by this confirmation overlay (`2` or `3`).
    pub const fn action_count(self) -> u8 {
        match self {
            Self::UsbOsBundlePrompt { bundle } if bundle.can_install => 3,
            Self::ApproveSshKey(_) => 3,
            _ => 2,
        }
    }

    /// Default focused action index when the overlay opens (`0` = leftmost `Cancel`/`OK`, `1` = `Pair`).
    pub const fn default_focus_idx(self) -> u8 {
        match self {
            Self::SspPasskey { .. } => 1,
            _ => 0,
        }
    }

    /// Default action focus when the overlay opens (`true` = Right/second action, `false` = Cancel/OK).
    pub const fn default_focus_right(self) -> bool {
        self.default_focus_idx() > 0
    }

    /// True ONLY when action `idx` is destructive (shifts the unclipped Kodo Luminous Beam to crimson).
    pub const fn is_destructive_action(self, idx: u8) -> bool {
        matches!(self, Self::ClearPairings | Self::ForgetHomeWifi) && idx == 1
    }

    /// Continuous crimson accent target (`0.0..=1.0`) for the Pass-3 right-column Kodo Luminous Beam.
    ///
    /// Critical warning alerts keep a crimson beam on `OK` (`1.0`) blending smoothly to a warm
    /// crimson-ice mix (`0.55`) on `Details`; `ClearPairings` and `ForgetHomeWifi` shift crimson
    /// strictly on their destructive confirm action (`idx == 1`).
    pub const fn beam_danger_target(self, idx: u8) -> f32 {
        match self {
            Self::CriticalWarning { .. } => {
                if idx == 0 {
                    1.0
                } else {
                    0.55
                }
            }
            Self::ClearPairings | Self::ForgetHomeWifi if idx == 1 => 1.0,
            _ => 0.0,
        }
    }
}
