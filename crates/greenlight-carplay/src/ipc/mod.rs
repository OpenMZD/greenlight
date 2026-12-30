// SPDX-License-Identifier: GPL-3.0-or-later
//! CarPlay Continuity Control & Metadata IPC Bridge (`cprxd` <-> `greenlightd`).
//!
//! Provides:
//! 1. Versioned NDJSON wire protocol over `cprxd`-bound Unix domain socket (`/run/cprxd/control.sock`).
//! 2. `SetNightMode(bool)` synchronization from Mazda VIP `0x00e0` headlights (`#1`).
//! 3. Brushed-silver Mazda OEM Return Icon provider metadata, loader, and strict PNG header/IHDR
//!    CRC-32 validator (`120` / `180` / `256` px).
//! 4. CarPlay Turn-by-Turn route guidance -> `greenlight_maps::HudCommand` / `HudManeuver` mapper
//!    for Mazda's pop-up windshield HUD (`car.hud`).
//! 5. Active phone-call state + monotonic start timestamp -> `MM:SS` duration feed for Kodo's
//!    centered `(400, 34)` top-bar mid-call timer.

mod guidance_and_call;
mod oem_icons;
mod transport;

pub use guidance_and_call::{
    CallDirection, CallStatus, CallTimerTracker, CarPlayCallState, CarPlayManeuverType,
    CarPlayRouteGuidance, CarPlayRouteState, DistanceUnits, MAX_CALL_DISPLAY_NAME_CHARS,
    MAX_HUD_ROAD_NAME_CHARS, format_call_duration_mm_ss,
};
pub use oem_icons::{
    DEFAULT_OEM_ICON_LABEL, MAX_OEM_ICON_BYTES, MAX_OEM_ICON_TOTAL_IW10_BYTES, OEM_ICON_FILENAMES,
    OEM_ICON_SIZES_PX, OemIconAsset, OemIconDescriptor, OemIconError, OemIconSet, PngInfo,
    png_crc32, validate_png_header,
};
#[cfg(unix)]
pub use transport::{ContinuityUnixConn, ContinuityUnixServer};
pub use transport::{NightModeOverride, NightModeSync};

use crate::location::{GnssFix, NmeaSentenceMask};
use crate::modes::{CarPlayHidAction, ModeChangeRequest, ModeStateSnapshot};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

// ── Protocol & Endpoint Constants ─────────────────────────────────────────────

pub const CONTINUITY_API_VERSION: u16 = 1;
/// Default `cprxd` runtime directory (`0750`, quarantined from `/run/mzd`).
pub const DEFAULT_CPRXD_RUN_DIR: &str = "/run/cprxd";
/// Default `cprxd`-bound Unix `SOCK_STREAM` (`0660`) control & metadata NDJSON socket.
pub const DEFAULT_CPRXD_CONTROL_SOCK: &str = "/run/cprxd/control.sock";
/// Default `cprxd`-bound Unix `SOCK_DGRAM` (`0660`) low-latency ASCII HID socket.
pub const DEFAULT_CPRXD_HID_SOCK: &str = "/run/cprxd/hid.sock";

/// AirPlay `/command hidSetInputMode` input-mode hint sent by iPhone to a HID device UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
pub enum HidInputMode {
    #[default]
    Default = 0,
    Character = 1,
    Scrolling = 2,
    ScrollingWithCharacters = 3,
    DialPad = 4,
}

impl HidInputMode {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Default),
            1 => Some(Self::Character),
            2 => Some(Self::Scrolling),
            3 => Some(Self::ScrollingWithCharacters),
            4 => Some(Self::DialPad),
            _ => None,
        }
    }
}

/// Hard upper bound on a single NDJSON Continuity IPC frame (prevents OOM DoS on 1 GiB CMU).
pub const MAX_IPC_LINE_BYTES: usize = 16 * 1024;
/// Maximum sanitized `RequestUi` URL length.
pub const MAX_REQUEST_UI_URL_BYTES: usize = 256;
/// Maximum sanitized `OemIconDescriptor.path` length.
pub const MAX_OEM_ICON_PATH_BYTES: usize = 256;
/// Maximum sanitized `SetOemIcons.label` length.
pub const MAX_OEM_ICON_LABEL_BYTES: usize = 64;
/// Maximum number of OEM icons per `SetOemIcons` command.
pub const MAX_OEM_ICONS_PER_CMD: usize = 8;

/// Minimum CarPlay spoken navigation (`AltAudio`) software gain offset in dB.
pub const MIN_NAV_GAIN_DB: f32 = -24.0;
/// Maximum CarPlay spoken navigation (`AltAudio`) software gain offset in dB.
pub const MAX_NAV_GAIN_DB: f32 = 12.0;

// ── Errors ────────────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum ContinuityIpcError {
    #[error("continuity IPC I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("continuity IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported continuity IPC version {actual} (expected {expected})")]
    UnsupportedVersion { expected: u16, actual: u16 },
    #[error("continuity IPC message too large ({actual} bytes > max {max})")]
    MessageTooLarge { max: usize, actual: usize },
    #[error("invalid continuity IPC field '{field}': {reason}")]
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    #[error("empty continuity IPC message")]
    EmptyMessage,
}

// ── Versioned NDJSON Wire Envelope ────────────────────────────────────────────

/// Versioned NDJSON envelope mirroring `greenlight_hal::HalEnvelope`.
#[must_use]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuityEnvelope {
    pub v: u16,
    pub ts_ms: u64,
    #[serde(flatten)]
    pub body: ContinuityMessage,
}

impl ContinuityEnvelope {
    pub fn command(ts_ms: u64, cmd: ContinuityCommand) -> Self {
        Self {
            v: CONTINUITY_API_VERSION,
            ts_ms,
            body: ContinuityMessage::Command(cmd),
        }
    }

    pub fn event(ts_ms: u64, evt: ContinuityEvent) -> Self {
        Self {
            v: CONTINUITY_API_VERSION,
            ts_ms,
            body: ContinuityMessage::Event(evt),
        }
    }

    pub fn to_ndjson_line(&self) -> Result<String, ContinuityIpcError> {
        let mut s = serde_json::to_string(self)?;
        s.push('\n');
        if s.len() > MAX_IPC_LINE_BYTES {
            return Err(ContinuityIpcError::MessageTooLarge {
                max: MAX_IPC_LINE_BYTES,
                actual: s.len(),
            });
        }
        Ok(s)
    }

    pub fn from_ndjson_line(line: &str) -> Result<Self, ContinuityIpcError> {
        if line.len() > MAX_IPC_LINE_BYTES {
            return Err(ContinuityIpcError::MessageTooLarge {
                max: MAX_IPC_LINE_BYTES,
                actual: line.len(),
            });
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err(ContinuityIpcError::EmptyMessage);
        }
        // Check protocol version before full body deserialization so future v2 variants
        // report `UnsupportedVersion` rather than a generic JSON parse failure.
        #[derive(Deserialize)]
        struct VersionProbe {
            v: u16,
        }
        let probe: VersionProbe = serde_json::from_str(trimmed)?;
        if probe.v != CONTINUITY_API_VERSION {
            return Err(ContinuityIpcError::UnsupportedVersion {
                expected: CONTINUITY_API_VERSION,
                actual: probe.v,
            });
        }
        let env: Self = serde_json::from_str(trimmed)?;
        env.validate_fields()?;
        Ok(env)
    }

    fn validate_fields(&self) -> Result<(), ContinuityIpcError> {
        match &self.body {
            ContinuityMessage::Event(ContinuityEvent::SessionState {
                connected: true,
                session_id: 0,
                ..
            }) => {
                return Err(ContinuityIpcError::InvalidField {
                    field: "session_id",
                    reason: "connected session_state requires monotonic session_id >= 1",
                });
            }
            ContinuityMessage::Event(_) => {}
            ContinuityMessage::Command(cmd) => match cmd {
                ContinuityCommand::RequestUi { url } => {
                    if url.len() > MAX_REQUEST_UI_URL_BYTES {
                        return Err(ContinuityIpcError::InvalidField {
                            field: "url",
                            reason: "exceeds maximum length",
                        });
                    }
                    if url.chars().any(char::is_control) {
                        return Err(ContinuityIpcError::InvalidField {
                            field: "url",
                            reason: "contains control characters",
                        });
                    }
                }
                ContinuityCommand::SetOemIcons { label, icons } => {
                    if label.len() > MAX_OEM_ICON_LABEL_BYTES || label.chars().any(char::is_control)
                    {
                        return Err(ContinuityIpcError::InvalidField {
                            field: "label",
                            reason: "invalid OEM icon label",
                        });
                    }
                    if icons.len() > MAX_OEM_ICONS_PER_CMD {
                        return Err(ContinuityIpcError::InvalidField {
                            field: "icons",
                            reason: "too many OEM icon descriptors",
                        });
                    }
                    for icon in icons {
                        if let Some(path) = icon.path.as_deref() {
                            validate_ipc_icon_path(path)?;
                        }
                    }
                }
                ContinuityCommand::SetNavGain { gain_db }
                    if !gain_db.is_finite()
                        || !(MIN_NAV_GAIN_DB..=MAX_NAV_GAIN_DB).contains(gain_db) =>
                {
                    return Err(ContinuityIpcError::InvalidField {
                        field: "gain_db",
                        reason: "must be finite and within -24.0..=+12.0 dB",
                    });
                }
                ContinuityCommand::DisconnectSession {
                    bt_mac: Some(mac), ..
                }
                | ContinuityCommand::ConnectSession { bt_mac: Some(mac) }
                    if mac.is_empty() || mac.len() > 32 || mac.chars().any(char::is_control) =>
                {
                    return Err(ContinuityIpcError::InvalidField {
                        field: "bt_mac",
                        reason: "must be non-empty, <= 32 chars, without control characters",
                    });
                }
                ContinuityCommand::ForgetDevice {
                    bt_mac,
                    controller_id,
                } => {
                    if let Some(mac) = bt_mac
                        && (mac.is_empty() || mac.len() > 32 || mac.chars().any(char::is_control))
                    {
                        return Err(ContinuityIpcError::InvalidField {
                            field: "bt_mac",
                            reason: "must be non-empty, <= 32 chars, without control characters",
                        });
                    }
                    if let Some(cid) = controller_id
                        && (cid.is_empty() || cid.len() > 128 || cid.chars().any(char::is_control))
                    {
                        return Err(ContinuityIpcError::InvalidField {
                            field: "controller_id",
                            reason: "must be non-empty, <= 128 chars, without control characters",
                        });
                    }
                }
                _ => {}
            },
        }
        Ok(())
    }
}

fn validate_ipc_icon_path(path: &str) -> Result<(), ContinuityIpcError> {
    if path.is_empty() || path.len() > MAX_OEM_ICON_PATH_BYTES {
        return Err(ContinuityIpcError::InvalidField {
            field: "icons.path",
            reason: "empty or exceeds maximum path length",
        });
    }
    if path.chars().any(char::is_control) {
        return Err(ContinuityIpcError::InvalidField {
            field: "icons.path",
            reason: "contains control characters",
        });
    }
    for comp in Path::new(path).components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(ContinuityIpcError::InvalidField {
                field: "icons.path",
                reason: "parent directory traversal ('..') forbidden",
            });
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ContinuityMessage {
    #[serde(rename = "cmd")]
    Command(ContinuityCommand),
    #[serde(rename = "event")]
    Event(ContinuityEvent),
}

/// Commands sent from `greenlightd` -> `cprxd`.
#[must_use]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContinuityCommand {
    /// Sync CarPlay appearance (`nightMode`) with Mazda VIP `0x00e0` headlights (`#1`).
    SetNightMode { enabled: bool },
    /// Execute an Apple CarPlay `/command changeModes` transition.
    ChangeModes { request: ModeChangeRequest },
    /// Ask CarPlay to open a specific UI surface (`"nowplaying:"`, `"maps:"`, `""`, etc.).
    RequestUi { url: String },
    /// Request an immediate H.264 IDR keyframe from CarPlay.
    RequestKeyframe,
    /// Send a Consumer / Telephony HID button action.
    SendHid { action: CarPlayHidAction },
    /// Advertise Mazda OEM return icon metadata (`120`/`180`/`256px` PNGs).
    SetOemIcons {
        label: String,
        icons: Vec<OemIconDescriptor>,
    },
    /// Push a vehicle/bench GNSS fix + pre-encoded NMEA 0183 sentences for iAP2 LocationInformation.
    SendLocation {
        fix: GnssFix,
        nmea_sentences: Vec<String>,
    },
    /// Adjust independent CarPlay spoken navigation (`AltAudio`) software gain (`-24.0..=+12.0` dB).
    SetNavGain { gain_db: f32 },
    /// Enable/disable Bose stereo L/R navigation split in `cprxd` (`enabled = bose_amp_present`)
    /// and optionally hold Ch 0 LEFT clear of Music (`hold = true`) while the Volume HUD is
    /// latched on `Nav` (plus an ~80 ms release tail after `SetVolumeHudHold(false)` so Bose
    /// finishes dropping `0x0187` before Music crossfades back onto Ch 0 LEFT).
    SetNavSplit { enabled: bool, hold: bool },
    /// Tear down any active CarPlay RTSP/iAP2 session and optionally clear `bt-last.txt` +
    /// in-memory auto-reconnect targets.
    DisconnectSession {
        #[serde(default)]
        clear_bt_last: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bt_mac: Option<String>,
    },
    /// Open or close a Bluetooth pairing window (`cprxd` `IPC_V1.md` §3.3): restores balanced
    /// Wi-Fi/BT radio coex and suppresses background auto-invites while `active == true`.
    SetPairingMode { active: bool },
    /// Forget a single paired device (tears down session, clears `bt-last.txt`, removes optional
    /// HAP `controller_id`, and restores balanced radio coex).
    ForgetDevice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bt_mac: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        controller_id: Option<String>,
    },
    /// Clear all paired controllers from `cprxd`'s HAP `PairingStore` and `bt-last.txt`.
    ClearPairings,
    /// Request a bounded flight-recorder diagnostic snapshot (`diag_dump` event).
    DumpDiag,
    /// Explicitly clear user-disconnect / pairing-mode suppression, optionally prioritize `bt_mac`
    /// for immediate Bluetooth paging, and boost mDNS discovery so CarPlay reconnects on demand
    /// (`cprxd` `IPC_V1.md` §3.3 #14).
    ConnectSession {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bt_mac: Option<String>,
    },
    /// Inform `cprxd` whether vehicle speakers / ACC audio output are awake so incoming
    /// CarPlay call audio setup defers cleanly during Door-Open Stealth Pre-Wake (`cprxd`
    /// `IPC_V1.md` §3.3 #16).
    SetAudioOutputReady { ready: bool },
}

/// Originating protocol source of a normalized phone-time observation (`cprxd` `IPC_V1.md` §3.4).
///
/// Each transport is reported independently so the Guest owns priority policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeObservationSource {
    Iap2DeviceTime,
    AirplayTimesync,
}

/// Events sent from `cprxd` -> `greenlightd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContinuityEvent {
    /// Initial handshake emitted by `cprxd`.
    Hello {
        rx_version: String,
        capabilities: Vec<String>,
    },
    /// CarPlay session connectivity changed.
    SessionState {
        connected: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        device_name: Option<String>,
        wireless: bool,
        /// Optional normalized peer IP address of the active CarPlay Wi-Fi session
        /// (`cprxd` `IPC_V1.md` §3.4; omitted when disconnected or on older receivers).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_ip: Option<String>,
        /// Optional receiver-provided Bluetooth MAC for wireless sessions (`IPC_V1.md` §3.4).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bt_mac: Option<String>,
        /// Strictly required monotonic per-`cprxd`-process session ID (`0` = idle/no-session
        /// attach replay with `connected: false`, `>= 1` = monotonic session epoch).
        session_id: u64,
    },
    /// CarPlay reported a resource / mode state update.
    ModesChanged { snapshot: ModeStateSnapshot },
    /// Apple iAP2 Turn-by-Turn route guidance update -> feeds `car.hud`.
    RouteGuidance { guidance: CarPlayRouteGuidance },
    /// Active phone call status + monotonic start timestamp -> feeds Kodo `(400, 34)` timer.
    CallState { call: CarPlayCallState },
    /// iPhone requested OEM return icons during AirPlay `/info` or iAP2 identification.
    OemIconRequested { sizes_px: Vec<u16> },
    /// iPhone sent iAP2 `StartLocationInformation` (`active = true`) or `StopLocationInformation`.
    LocationControl {
        active: bool,
        mask: NmeaSentenceMask,
    },
    /// Acknowledgement that CarPlay applied `SetNightMode`.
    NightModeAck { enabled: bool },
    /// iPhone sent AirPlay `/command hidSetInputMode` for a HID device UUID (Issue #12).
    HidSetInputMode { uuid: String, mode: HidInputMode },
    /// iPhone sent AirPlay `/command disableBluetooth` after Wi-Fi CarPlay + iAP2 came online (Issue #11).
    DisableBluetooth { device_id: String },
    /// Spoken CarPlay `AltAudio` stream liveness edge (true ONLY while a spoken prompt is playing).
    AltAudioState { active: bool },
    /// Wi-Fi/BT TDM radio coexistence priority hint from `cprxd` (`IPC_V1.md` §3.4).
    /// Forwarded to `mzdd` via `HalCommand::SetRadioCoex { wifi_priority }`.
    RadioPriority { wifi_priority: bool },
    /// Bounded flight-recorder diagnostic snapshot emitted in response to `DumpDiag`.
    DiagDump {
        uptime_ms: u64,
        errors: u32,
        audio_trims: u32,
        coex_watchdogs: u32,
        sessions_connected: u32,
        ring_bytes: usize,
        truncated: bool,
        lines: Vec<String>,
    },
    /// Normalized phone-time observation from iAP2 `DeviceTimeUpdate` or AirPlay timing sync
    /// (`cprxd` `IPC_V1.md` §3.4). `valid = false` with `utc_ms = None` indicates invalidation /
    /// session teardown.
    TimeObservation {
        source: TimeObservationSource,
        valid: bool,
        observed_mono_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        utc_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        utc_offset_min: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dst_offset_min: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uncertainty_ms: Option<u32>,
    },
}
