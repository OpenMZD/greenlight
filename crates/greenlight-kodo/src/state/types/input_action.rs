//! Input events entering `KodoEngine` and semantic actions emitted to the daemon/HAL.

use greenlight_maps::HudManeuver;
use mzd_protocol::{
    AudioEqParam, BodyLightingWipersEvent, EnergyEconomyEvent, IgnitionState, MaintenanceAction,
    MaintenanceEvent, PowertrainTelemetry, SafetyAdasEvent, UsbUpdateMode, VehicleDynamicsEvent,
    VehicleGear, VehicleSettingKey, VehicleWarningsEvent,
};

use super::super::data::{KodoVehicleState, SettingCategoryId, StackStr};
use super::super::vehicle::{KodoMaintenanceSchedules, RECENT_DRIVES_MAX, RecentDriveEntry};
use super::{
    AudioSource, AudioStream, DevLiveSshUi, DevSyncConfigUi, DevUploadStatusUi, DevWifiSetupUi,
    HardKey, KodoSettingValue, MapGuidanceUiState, MapOrientation, Screen, SshAuthDecision,
    SystemLifecycleUiState, TonePreset, TouchEventKind, UsbOsBundleUi,
};

/// All inputs entering the Kodo state machine (hardware Commander, Touch, and Car HAL events).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KodoInput {
    CommanderRotate(i8),
    KeyPress(HardKey),
    /// Key release edge (dispatched by Commander/button router).
    KeyRelease(HardKey),
    /// Stateful OS-switcher return from CarPlay (Long-Press Home / Favorites toggle):
    /// restores the exact saved native screen, Home stop, and Settings subpage/scroll.
    ToggleReturnFromCarPlay,
    Touch {
        kind: TouchEventKind,
        x: f32,
        y: f32,
    },
    /// Car HAL / vehicle events
    ReverseChanged {
        engaged: bool,
    },
    IlluminationChanged {
        day_mode: bool,
    },
    SteeringAngleDeg(f32),
    /// Issue #29: Live ADV7180 backup camera video signal lock state (FMVSS 111 degraded UX).
    CameraSignalChanged(bool),
    /// Hardware ADV7182 backup camera signal lock + warm-up state for crisp 150 ms fade-in
    /// and clean warm-up error suppression (`<= 1.5 s` while OEM camera powers up).
    ReverseCameraSignal {
        locked: bool,
        warming_up: bool,
    },
    CarPlayConnected(bool),
    /// Issue #28: Live connected or active CarPlay iPhone name.
    CarPlayDeviceName(StackStr<32>),
    /// Issue #28: Calm hardware / Wi-Fi / MFi CarPlay fault (or `None` to clear).
    CarPlayFault(Option<StackStr<64>>),
    /// Issue #28: Incoming BlueZ SSP 6-digit numeric comparison passkey confirmation request.
    SspConfirmRequest {
        device_name: StackStr<32>,
        passkey: u32,
    },
    /// Issue #28: Cancel/clear an active SSP confirmation overlay (e.g. phone cancelled or timed out).
    SspConfirmCleared,
    WakeSleep {
        awake: bool,
    },
    /// Manual or auto `SCREEN_OFF` edge from Layer 1 (`off = true` triggers the `340 ms` optical
    /// blur-to-black curtain; `off = false` triggers the `300 ms` emergence; bypassed in Reverse).
    ScreenOffChanged {
        off: bool,
    },
    ActiveAudioStreamChanged(AudioStream),
    /// Real hardware TLV320AIC310x low-pass RMS level (0.0..=1.0), or None for synthetic demo envelope.
    ExternalAudioRms(Option<f32>),
    /// Clock, real date string, validity (`time() >= 2020-01-01`), & ambient CAN telemetry.
    ClockSync {
        hour_24: u8,
        minute: u8,
        date_label: StackStr<24>,
        clock_valid: bool,
        outside_temp_f: Option<i16>,
    },
    SetTone(TonePreset),
    SetAudioSource(AudioSource),
    GoScreen(Screen),
    /// Issue #1 smooth night-driving compositor black-scrim alpha (`0.0` = awake, `1.0` = black).
    /// Unconditionally bypassed whenever hardware Reverse is active (FMVSS 111).
    SetNightScrim(f32),
    /// Issue #10 authoritative CarPlay active call duration in seconds (`None` = no active call),
    /// driving Kodo's centered `(400, 34)` top-bar mid-call timer.
    CallTimerSync(Option<u32>),
    /// Semantic deglitched volume UI sync from `mzdd` (`EvtVolumeUi`):
    /// carries BOTH `display_stream` AND `latched_stream` plus `music_muted`, `show_overlay`,
    /// and `is_user_mute` so Nav-latched + Music-mute never jumps the slider or unmutes Music.
    VolumeUiSync {
        display_stream: AudioStream,
        latched_stream: AudioStream,
        level: u8,
        music_muted: bool,
        show_overlay: bool,
        is_user_mute: bool,
    },
    /// Issue #24: Installed `.glmap` pack state & real geographic bounds center.
    MapPackChanged {
        loaded: bool,
        region: StackStr<48>,
        center_lat: f64,
        center_lon: f64,
    },
    /// Issue #24: Validated live GNSS fix updating vehicle position, heading, and follow camera.
    MapGpsFix {
        lat_deg: f64,
        lon_deg: f64,
        heading_deg: f32,
        speed_mps: f32,
    },
    /// Issue #24: GNSS fix lost / unavailable (hides vehicle cursor & shows quiet `"Searching for GPS…"`).
    MapGpsLost,
    /// Issue #24: Live turn-by-turn guidance update from `greenlight_maps::GuidanceEngine`.
    MapGuidanceUpdated {
        state: MapGuidanceUiState,
        maneuver: HudManeuver,
        distance_to_maneuver_m: u32,
        remaining_distance_m: u32,
        eta_seconds: u32,
        road_name: StackStr<48>,
        destination_name: StackStr<48>,
    },
    /// Issue #24: Programmatic zoom / orientation / recenter controls (CLI / bench HIL / tests).
    MapSetZoom(f32),
    MapSetOrientation(MapOrientation),
    MapRecenter,
    /// Issue #31 Track 3: Capability-gated OEM vehicle settings & EQ snapshot (zero heap allocation).
    VehicleCapabilitiesUpdated(KodoVehicleState),
    /// Focus a Settings category by stable [`SettingCategoryId`] regardless of 4-tab vs 5-tab layout.
    FocusSettingsCategory(SettingCategoryId),
    /// Issue #54/#55: Zero-SD storage, first-boot USB notice, vehicle safety interlocks, verified USB Key,
    /// and Step-3 lifecycle operation status snapshot.
    SystemLifecycleUpdated(SystemLifecycleUiState),
    /// Layer-1 `EvtUsbBundleReady` (`0x0015`) verified removable USB OS bundle presence/removal.
    UsbOsBundleChanged(Option<UsbOsBundleUi>),
    /// Live vehicle speed (`0.1 km/h`) from `/run/mzd/state.shm` / `EvtVehicle` for 0 ms motion hide.
    VehicleSpeedChanged(u16),
    /// Authoritative sharp CarPlay DMABUF/SHM video frame readiness (`true` ONLY once a
    /// live sharp frame is bound on GPU; drives serene blur-hold until crisp frame arrives).
    CarPlayVideoReady(bool),
    /// Average luminance (`0..=255`) sampled from the right edge (`x=680..780, y=140..340`) of
    /// live CarPlay/Reverse video (`None` on native screens / no video) for Auto Daylight Pearl <->
    /// Night Smoked Volume HUD adaptation (`>=168` Pearl, `<=132` Night).
    RightEdgeLuma(Option<u8>),
    /// Normalized i-ELOOP / fuel economy / i-stop snapshot (`EvtEnergyEconomy`, `0x001E`).
    EnergyEconomyUpdated(EnergyEconomyEvent),
    /// Normalized oil life / oil level / wrench snapshot (`EvtMaintenance`, `0x0021`).
    MaintenanceUpdated(MaintenanceEvent),
    /// Live vehicle motion & gear snapshot (`HalEvent::Vehicle`) driving wheel rotation
    /// and parked-only safety interlocks on Vehicle resets and Settings -> Vehicle rows.
    VehicleMotionUpdated {
        speed_kph_x10: u16,
        gear: VehicleGear,
        parking_brake: bool,
    },
    /// Live ignition state (`HalEvent::Power`) driving `"Ignition Required"` interlocks.
    IgnitionStateChanged(IgnitionState),
    /// Normalized powertrain telemetry (`HalEvent::Powertrain`, `0x0016`: RPM, speed,
    /// coolant temp, odometer, fuel level, CAN 12 V rail, pedal position).
    PowertrainUpdated(PowertrainTelemetry),
    /// Calibrated ATOD ADC 12 V rail in millivolts (`StateSnapshot::battery_mv_opt` / `HalEvent::Power`).
    BatteryVoltageUpdated(Option<u16>),
    /// Validated UTC epoch day (`unix_s / 86400`) for maintenance calendar tracking.
    UtcDayUpdated(Option<u32>),
    /// Hydrate persisted recent prior drives from `$MZD_GUEST_DIR/settings.json`.
    RecentDrivesLoaded {
        entries: [RecentDriveEntry; RECENT_DRIVES_MAX],
        len: usize,
    },
    /// Hydrate persisted Maintenance schedules & baselines from `$MZD_GUEST_DIR/settings.json`.
    MaintenanceSchedulesLoaded(KodoMaintenanceSchedules),
    /// Authoritative `AckStatus::Ok` from `mzdd` on a user Maintenance reset, triggering
    /// the emerald chassis reset-wave sweep animation.
    MaintenanceResetConfirmed,
    /// Roll back optimistic `oil_flexible` toggle in `KodoEngine` when `mzdd` rejects
    /// `MAINT_ACTION_SET_OIL_MONITOR_MODE` or HAL is disconnected.
    OilMonitorModeReverted(bool),
    /// Normalized read-only vehicle telltale aggregation (`EvtVehicleWarnings`, `0x0022`).
    VehicleWarningsUpdated(VehicleWarningsEvent),
    /// Normalized restraint, BSM/RCTA, ABS/DSC, and ADAS status (`EvtSafetyAndAdas`, `0x001B`).
    SafetyAdasUpdated(SafetyAdasEvent),
    /// Normalized cabin lighting, wiper, and fluid status (`EvtBodyLightingWipers`, `0x001A`).
    BodyLightingWipersUpdated(BodyLightingWipersEvent),
    /// Normalized `10 Hz` IMU and hydraulic brake pressure snapshot (`EvtVehicleDynamics`, `0x001D`).
    VehicleDynamicsUpdated(VehicleDynamicsEvent),
    /// Clear all cached vehicle warning snapshots and reset ignition-cycle modal acknowledgments
    /// (called on HAL disconnect/reconnect or ACC-off/sleep).
    ClearVehicleWarnings,
    /// Hydrate Developer Options flags, saved Home Wi-Fi SSID, SSH config presence, queued drives,
    /// and derived SoftAP SSID from `greenlight-daemon`.
    DevSyncConfigSnapshot(DevSyncConfigUi),
    /// Live ephemeral iPhone QR Wi-Fi & SSH setup status and token URL from `greenlight-daemon`.
    DevWifiSetupUpdate(DevWifiSetupUi),
    /// Live RAM/queued drive log upload progress and result from `greenlight-daemon`.
    DevUploadStatusUpdate(DevUploadStatusUi),
    /// Live parked-only Home Wi-Fi SSH Debug state and assigned IP address from `greenlight-daemon`.
    DevLiveSshUpdate(DevLiveSshUi),
    /// Parked-only ADB-style SSH public key or OpenSSH CA approval prompt from `greenlight-daemon`.
    DevSshAuthPrompt {
        request_id: u64,
        is_ca_cert: bool,
        key_type: StackStr<32>,
        fingerprint: StackStr<64>,
        principal_hint: StackStr<48>,
    },
    /// Daemon-initiated dismissal (timeout/cancel) of a pending ADB-style SSH approval prompt.
    DevSshAuthPromptDismissed {
        request_id: u64,
    },
}

pub use mzd_protocol::CameraMode;

/// Separate reported capture from the next-boot preference. Read-only sessions have no selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraModeUi {
    pub current: &'static str,
    pub next: Option<CameraMode>,
}

impl CameraModeUi {
    pub const MODES: [CameraMode; 3] = [
        CameraMode::Standard,
        CameraMode::Progressive,
        CameraMode::Auto,
    ];
    pub const LABELS: [&'static str; 3] = ["Standard 30i", "Progressive 60p", "Auto"];

    pub const fn index(mode: CameraMode) -> usize {
        match mode {
            CameraMode::Standard => 0,
            CameraMode::Progressive => 1,
            CameraMode::Auto => 2,
        }
    }
}

/// Semantic actions emitted to `greenlight-daemon` / `greenlight-hal` / CarPlay provider.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KodoAction {
    FocusCarPlay {
        deep_link_maps: bool,
    },
    ReturnFromCarPlay,
    SetFmFrequencyKhz(u32),
    SetAudioSource(AudioSource),
    UsbSetPlaying(bool),
    UsbSelectTrack(usize),
    SetVolume {
        stream: AudioStream,
        level: u8,
        muted: bool,
    },
    SetDayMode(bool),
    SetNightTrim(i8),
    SetCameraMode(CameraMode),
    SettingChanged {
        cat_idx: usize,
        row_idx: usize,
        value: i32,
    },
    /// Issue #28: Begin bounded 120 s BlueZ Discoverable + Pairable window.
    StartBtPairing,
    /// Issue #28: Immediately turn BlueZ Discoverable + Pairable OFF (WL1285Q coex #11).
    /// `expired == true` indicates the 120 s timed window elapsed naturally.
    CancelBtPairing {
        expired: bool,
    },
    /// Issue #28: Request connection to paired phone index `idx` (auto-disconnecting any active other phone).
    ConnectPairedDevice(usize),
    /// Disconnect active session for paired phone `index` (verified by `name`) without
    /// removing its Bluetooth bond or shrinking persistent vaults (`clear_bt_last: false`).
    DisconnectPairedDevice {
        index: usize,
        name: StackStr<32>,
    },
    /// Cancel an in-flight Bluetooth/CarPlay connection attempt from the paired list.
    CancelBtConnect,
    /// Instant 1-push removal of paired phone `index` (with target `name` guard so async
    /// same-frame list reorders fail closed and never delete the wrong phone).
    ForgetPairedDevice {
        index: usize,
        name: StackStr<32>,
    },
    /// Issue #28: Driver accepted or rejected 6-digit Bluetooth SSP confirmation.
    RespondSspConfirm {
        accepted: bool,
    },
    /// Issue #28: Driver tapped `"Retry CarPlay"` on Mode 3 fault screen.
    RetryCarPlay,
    /// Issue #29: Driver confirmed 2-step `"Reboot to Stock Mazda"` (`greenlight-boot skip-once` + reboot).
    RequestRebootToStock,
    /// Issue #29: Driver confirmed 2-step `"Clear All Pairings"` (wipe BlueZ + HomeKit vaults).
    RequestClearPairings,
    /// Issue #31 Track 3: Driver adjusted a verified `VBS_AM` amplifier / Bose EQ control.
    SetAudioEq {
        param: AudioEqParam,
        value: i8,
    },
    /// Issue #31 Track 3: Driver adjusted a verified OEM BCM or ADD HUD vehicle setting.
    SetVehicleSetting {
        key: VehicleSettingKey,
        value: KodoSettingValue,
    },
    /// Issue #31 Track 3: Driver adjusted verified ADD HUD brightness (`0..=100%`).
    SetHudBrightness {
        percent: u8,
    },
    /// Driver selected `Boot Options…` in Settings -> System (hands off directly to standalone `mzd-boot`).
    RequestEnterBootMenu,
    /// Issue #55: Driver confirmed verified Ed25519 USB Key Update / Reinstall.
    RequestUsbUpdate,
    /// Native Kodo USB modal (`GUEST_CAP_BOOT_UI`): driver selected `Try` or `Install` (hands off directly to `mzd-boot`).
    RequestUsbOsUpdate {
        mode: UsbUpdateMode,
    },
    /// Issue #55: Driver dismissed first-boot removable-USB notice (also auto-clears on USB unplug).
    DismissFirstBootNotice,
    /// Issue #55: Driver dismissed Step-3 fail-closed `Failed` cancel screen (`[Done]`).
    DismissLifecycleFailure,
    /// Driver confirmed a parked-only Maintenance or Average Fuel reset (`CmdMaintenanceAction`).
    MaintenanceAction(MaintenanceAction),
    /// Maintenance schedule or baseline changed in Kodo -> persist to `$MZD_GUEST_DIR`
    /// and sync cluster `0x0145`/`0x0131` reminders when parked + IG-ON.
    MaintenanceSchedulesUpdated(KodoMaintenanceSchedules),
    /// Driver unlocked or toggled Developer Options visibility (`Settings -> System`).
    SetDeveloperMode {
        enabled: bool,
    },
    /// Driver toggled `Auto-Download Updates` inside `Settings -> System -> Wi-Fi & Updates`.
    SetAutoDownloadUpdates {
        enabled: bool,
    },
    /// Driver toggled `Share Diagnostics` inside `Settings -> System -> Wi-Fi & Updates`.
    SetDevAutoUploadLogs {
        enabled: bool,
    },
    /// Driver opened parked-only `Internet Wi-Fi Setup` QR view.
    StartDevWifiSetup,
    /// Driver exited or fail-closed interlock aborted `Internet Wi-Fi Setup` QR view.
    StopDevWifiSetup,
    /// Driver pressed parked-only `Upload Diagnostics Now`.
    TriggerDevUploadNow,
    /// Driver toggled (or driving interlock disabled) parked-only `Home Wi-Fi SSH Debug`.
    SetDevLiveSshDebug {
        enabled: bool,
    },
    /// Driver opened a bounded ADB-style SSH key/CA authorization window while parked.
    OpenDevSshAuthWindow {
        duration_secs: u16,
    },
    /// Driver (or fail-closed safety interlock) responded to an on-screen SSH key/CA approval prompt.
    RespondDevSshAuth {
        request_id: u64,
        decision: SshAuthDecision,
    },
    /// Driver confirmed `Forget Saved Wi-Fi` destructive modal.
    ForgetDevHomeWifi,
    RequestDeepSleep,
}
