//! Domain-grouped, zero-allocation per-frame visual snapshot (`KodoFrameState`).

use super::super::data::{SETTINGS_CATS, StackStr, settings_cat_x};
use super::super::horizon::{BtPairingSession, HorizonState};
use super::super::nav::NavRoute;
use super::super::vehicle::{EconomyChartView, FuelEconomyUnit, KodoVehicleTelemetry};
use super::super::vehicle_3d::Vehicle3dFrame;
use super::super::warnings::ActiveWarningsSnapshot;
use super::{
    AudioSource, AudioStream, BootVeilPhase, CarPlayLinkStatus, ConfirmKind, FmMode,
    LifecycleOpState, MORPH_N, MapFrameState, Pose3D, ReverseExitPhase, SET_ROW_TOP,
    STANDBY_ROW_TOP, Screen, SettingsZone, StandbyMode, SystemLifecycleUiState, UsbDriveState,
    VehicleTab, VehicleZone, VolHudPhase,
};

/// Typed ADV7182 backup camera lock & warm-up readiness state for Reverse rendering.
///
/// Makes contradictory combinations (such as live AND unavailable, or warming up AND unavailable)
/// unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReverseCameraReadiness {
    /// Hardware ADV7182 camera signal is locked and delivering live video frames.
    #[default]
    Live,
    /// Not in Reverse and no camera lock is currently held (honest live cold-start idle).
    NoSignalIdle,
    /// In Reverse and awaiting ADV7182 signal lock within `REVERSE_WARMUP_TIMEOUT_SECS`.
    /// When `hold_black` is true (cold-boot Reverse or mid-Reverse dropout after lock), the
    /// renderer holds pure `#000000` obsidian instead of keeping the outgoing frame visible.
    WarmingUp { hold_black: bool },
    /// In Reverse with no camera signal past warm-up timeout (shows FMVSS 111 degraded notice).
    Unavailable,
}

impl ReverseCameraReadiness {
    #[inline]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }

    #[inline]
    pub const fn is_warming_up(self) -> bool {
        matches!(self, Self::WarmingUp { .. })
    }

    #[inline]
    pub const fn is_unavailable(self) -> bool {
        matches!(self, Self::Unavailable)
    }

    #[inline]
    pub const fn hold_black_during_warmup(self) -> bool {
        matches!(self, Self::WarmingUp { hold_black: true })
    }
}

/// Per-frame Reverse camera, steering guide, and seamless exit transition snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverseFrameState {
    /// Instant `0.0` or `1.0` FMVSS 111 Reverse cut weight.
    pub w: f32,
    pub steer_deg: f32,
    pub has_live_steering: bool,
    pub camera: ReverseCameraReadiness,
    /// Smooth `200 ms easeOutCubic` Reverse entry crossfade progress (`0.0 -> 1.0`) once CVBS locks.
    pub video_alpha: f32,
    pub exit_phase: ReverseExitPhase,
    pub exit_progress: f32,
    /// True during a cold boot or watchdog respawn directly into hardware Reverse.
    pub cold_boot: bool,
}

impl Default for ReverseFrameState {
    fn default() -> Self {
        Self {
            w: 0.0,
            steer_deg: -14.0,
            has_live_steering: true,
            camera: ReverseCameraReadiness::Live,
            video_alpha: 0.0,
            exit_phase: ReverseExitPhase::Idle,
            exit_progress: 0.0,
            cold_boot: false,
        }
    }
}

/// Per-frame CarPlay session status and unified rack-focus enter/exit transition snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CarPlayFrameState {
    pub w: f32,
    pub bg_vis: f32,
    pub live: bool,
    /// True once a sharp live CarPlay video frame (DMABUF/SHM) is currently bound on GPU.
    pub video_ready: bool,
    /// True when CarPlay session is live and queued to foreground as soon as first IDR binds.
    pub pending_foreground: bool,
    /// True throughout the `320 ms` `Veil -> CarPlay` unblur so Home never peeks behind CarPlay.
    pub enter_from_boot_veil: bool,
    pub status: CarPlayLinkStatus,
    pub device_name: StackStr<32>,
    pub fault_reason: StackStr<64>,
    pub enter_from: Option<Screen>,
    pub exit_to: Option<Screen>,
    pub enter_start_bg_vis: f32,
    pub enter_plane_alpha: f32,
    pub unblur: f32,
}

impl Default for CarPlayFrameState {
    fn default() -> Self {
        Self {
            w: 0.0,
            bg_vis: 1.0,
            live: true,
            video_ready: true,
            pending_foreground: false,
            enter_from_boot_veil: false,
            status: CarPlayLinkStatus::Connected,
            device_name: StackStr::from_str_trunc("Wireless CarPlay"),
            fault_reason: StackStr::new(),
            enter_from: None,
            exit_to: None,
            enter_start_bg_vis: 0.0,
            enter_plane_alpha: 0.0,
            unblur: 0.0,
        }
    }
}

/// Per-frame Sculpted Mazda Crest Boot Veil snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BootVeilFrameState {
    pub phase: BootVeilPhase,
    pub elapsed_s: f32,
    pub alpha: f32,
    pub scale: f32,
}

impl Default for BootVeilFrameState {
    fn default() -> Self {
        Self {
            phase: BootVeilPhase::Inactive,
            elapsed_s: 0.0,
            alpha: 0.0,
            scale: 1.0,
        }
    }
}

impl BootVeilFrameState {
    /// True whenever the Sculpted Mazda Crest Boot Veil is visible (`Active` or `140 ms` dissolve).
    #[inline]
    pub const fn visible(&self) -> bool {
        !matches!(self.phase, BootVeilPhase::Inactive) && self.alpha > 0.002
    }
}

/// Per-frame Bluetooth Pairing, CarPlay Standby, and Spatial Device Horizon snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PairingFrameState {
    pub standby_mode: StandbyMode,
    pub standby_row_idx: usize,
    pub standby_row_y: f32,
    /// Authoritative logical Bluetooth discoverability state (immediately `Idle` on Stop).
    pub session: BtPairingSession,
    /// Visual Pairing state rendered during active display and latched across smooth exit fades.
    pub visual_session: BtPairingSession,
    pub horizon: HorizonState,
    pub adapter_name: StackStr<32>,
    pub dive_s: f32,
    pub dev_idx: usize,
    pub dev_pos_s: f32,
    pub morph_s: f32,
    pub can_down_bump_devices: bool,
    /// One-shot hint (`"Allow CarPlay on your iPhone"`) set ONLY after a brand-new BT pairing completes.
    pub just_paired_hint: bool,
}

impl Default for PairingFrameState {
    fn default() -> Self {
        Self {
            standby_mode: StandbyMode::Pairing,
            standby_row_idx: 0,
            standby_row_y: STANDBY_ROW_TOP,
            session: BtPairingSession::Idle,
            visual_session: BtPairingSession::Idle,
            horizon: HorizonState::Closed,
            adapter_name: StackStr::from_str_trunc("Mazda Greenlight"),
            dive_s: 0.0,
            dev_idx: 0,
            dev_pos_s: 0.0,
            morph_s: 0.0,
            can_down_bump_devices: false,
            just_paired_hint: false,
        }
    }
}

/// Per-frame reusable Zero-Box Confirmation Overlay & first-boot notice snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfirmFrameState {
    pub active: Option<ConfirmKind>,
    /// Visual confirmation kind retained strictly during smooth Z-depth exhale (`w > 0.005`),
    /// always `None` at 0 ms during FMVSS 111 Reverse.
    pub visual: Option<ConfirmKind>,
    pub w: f32,
    pub focus_right: bool,
    pub focus_idx: u8,
    /// Action index explicitly selected during committed dismiss (`None` while open or on Reverse).
    pub committed_idx: Option<u8>,
    pub focus_y: f32,
    pub focus_vel: f32,
    pub danger: f32,
    /// True when sticky first-boot removable-USB notice should render (0 ms Reverse/unplug cleared).
    pub first_boot_notice_visible: bool,
}

impl Default for ConfirmFrameState {
    fn default() -> Self {
        Self {
            active: None,
            visual: None,
            w: 0.0,
            focus_right: false,
            focus_idx: 0,
            committed_idx: None,
            focus_y: 201.0,
            focus_vel: 0.0,
            danger: 0.0,
            first_boot_notice_visible: false,
        }
    }
}

/// Per-frame FM Radio & USB Audio snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioFrameState {
    pub source: AudioSource,
    pub usb_drive_state: UsbDriveState,
    pub fm_tuner_available: bool,
    pub usb_w: f32,
    pub fm_mode: FmMode,
    pub preset_idx: usize,
    pub tuned_freq: f32,
    pub fm_needle_x: f32,
    pub fm_preset_x: f32,
    pub fm_fine_w: f32,
    pub fm_energy: f32,
    pub audio_rms: f32,
    pub usb_idx: usize,
    pub usb_playing: bool,
    pub usb_pos_s: f32,
}

impl Default for AudioFrameState {
    fn default() -> Self {
        Self {
            source: AudioSource::Fm,
            usb_drive_state: UsbDriveState::Ready,
            fm_tuner_available: true,
            usb_w: 0.0,
            fm_mode: FmMode::Presets,
            preset_idx: 2,
            tuned_freq: 91.5,
            fm_needle_x: 174.7,
            fm_preset_x: 333.6,
            fm_fine_w: 0.0,
            fm_energy: 0.74,
            audio_rms: 0.0,
            usb_idx: 0,
            usb_playing: true,
            usb_pos_s: 134.0,
        }
    }
}

/// Per-frame Sculpted Right Crescent Volume HUD & active call timer snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VolumeFrameState {
    pub phase: VolHudPhase,
    pub anim_t: f32,
    pub alpha: f32,
    pub norm: f32,
    pub remembered_norm: f32,
    pub energy: f32,
    pub wave_pulse: f32,
    pub mute_s: f32,
    pub pearl_w: f32,
    pub label_w: f32,
    pub rgb: [f32; 3],
    pub stream: AudioStream,
    pub level: u8,
    pub muted: bool,
    /// Authoritative Music-stream mute state (always honest even while latched on `Nav`/`Phone`).
    pub music_muted: bool,
    pub impulse: f32,
    pub active_call_secs: Option<u32>,
}

impl Default for VolumeFrameState {
    fn default() -> Self {
        Self {
            phase: VolHudPhase::Hidden,
            anim_t: 0.0,
            alpha: 0.0,
            norm: 0.60,
            remembered_norm: 0.60,
            energy: 0.0,
            wave_pulse: 0.0,
            mute_s: 0.0,
            pearl_w: 0.0,
            label_w: 0.0,
            rgb: [0.96, 0.98, 1.0],
            stream: AudioStream::Music,
            level: 24,
            muted: false,
            music_muted: false,
            impulse: 0.0,
            active_call_secs: None,
        }
    }
}

/// Per-frame Native Kodo Vehicle App snapshot (`i-ELOOP` / `Maintenance` / `Economy`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleFrameState {
    pub tab: VehicleTab,
    pub zone: VehicleZone,
    pub action_idx: usize,
    pub tab_x: f32,
    pub cap_s: f32,
    pub regen_glow: f32,
    pub supply_glow: f32,
    pub ieloop_equipped: bool,
    pub eco_chart_view: EconomyChartView,
    pub fuel_unit: FuelEconomyUnit,
    pub maint_focus_row: usize,
    pub maint_editing: bool,
    pub maint_edit_row: usize,
    pub maint_adjusting: bool,
    pub maint_reset_wave: f32,
    pub tel: KodoVehicleTelemetry,
    pub imperial: bool,
}

impl Default for VehicleFrameState {
    fn default() -> Self {
        Self {
            tab: VehicleTab::IEloop,
            zone: VehicleZone::Tabs,
            action_idx: 0,
            tab_x: 188.0,
            cap_s: 0.0,
            regen_glow: 0.0,
            supply_glow: 0.0,
            ieloop_equipped: false,
            eco_chart_view: EconomyChartView::Skyline15Min,
            fuel_unit: FuelEconomyUnit::MpgUs,
            maint_focus_row: 0,
            maint_editing: false,
            maint_edit_row: 0,
            maint_adjusting: false,
            maint_reset_wave: 0.0,
            tel: KodoVehicleTelemetry::default(),
            imperial: true,
        }
    }
}

/// Per-frame top-bar clock, date, and ambient temperature telemetry snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockFrameState {
    pub hour_24: u8,
    pub min: u8,
    pub valid: bool,
    pub date_label: StackStr<24>,
    pub is_24h: bool,
    pub outside_temp_f: Option<i16>,
}

impl Default for ClockFrameState {
    fn default() -> Self {
        Self {
            hour_24: 9,
            min: 41,
            valid: true,
            date_label: StackStr::from_str_trunc("SAT · DEC 5"),
            is_24h: false,
            outside_temp_f: Some(71),
        }
    }
}

/// Complete, immutable per-frame visual snapshot produced by `KodoEngine::step()` with zero allocations.
#[derive(Debug, Clone)]
pub struct KodoFrameState {
    pub time_s: f32,
    pub awake: bool,
    pub wake: f32,
    /// Linear `0.0..=1.0` progress across the cohesive `520 ms` 4-stage First Breath reveal
    /// (`1.0` once settled; matches `wake` during ACC-OFF exhale).
    pub wake_reveal_u: f32,
    pub wake_text: f32,
    /// Smooth night-driving compositor black scrim (`0.0..=1.0`; forced `0.0` in Reverse).
    pub night_scrim_alpha: f32,
    /// Smooth optical blur-to-black curtain for manual/auto Screen Off (`0.0` = visible,
    /// `1.0` = pure `#000000`; unconditionally `0.0` at 0 ms during FMVSS 111 Reverse).
    pub screen_curtain: f32,
    pub screen: Screen,
    pub prev_screen: Screen,

    pub screen_w: [f32; 3], // [home, settings, fm]
    pub maps_w: f32,
    pub vehicle_w: f32,
    pub standby_w: f32,
    pub day_w: f32,
    pub effective_day_mode: bool,

    pub cam_z: f32,
    pub cam_vel: f32,
    pub cam_pose: [f32; 4], // [roll, yaw, pitch, motion_energy]
    pub col_a: [f32; 3],
    pub col_b: [f32; 3],

    pub pose_cp: Pose3D,
    pub pose_home: Pose3D,
    pub pose_set_rail: Pose3D,
    pub pose_set_pane: Pose3D,
    pub pose_fm: Pose3D,
    pub pose_maps: Pose3D,
    pub pose_vehicle: Pose3D,
    pub pose_standby: Pose3D,

    pub focus_pos: [f32; 2],
    pub ripple: f32,
    pub cp_wave: f32,

    // Home carousel & Boot Auto-Launch Latch
    pub home_idx: usize,
    pub home_scroll: f32,
    pub home_scroll_vel: f32,
    pub dot_pos: [f32; 2],    // [lead, trail]
    pub bg_weights: [f32; 5], // [carplay, fm_usb, maps, vehicle, settings]
    pub glyph_a: [[f32; 2]; MORPH_N + 1],
    pub glyph_b: [[f32; 2]; MORPH_N + 1],
    pub boot_auto_launch_armed: bool,

    // Navigation stack snapshot
    pub nav_route: NavRoute,
    pub nav_depth: u8,

    // Settings & inline phone expansion
    pub set_zone: SettingsZone,
    pub set_cat_idx: usize,
    pub set_row_idx: usize,
    pub set_scroll_y: f32,
    pub cat_x: f32,
    pub row_screen_y: f32,
    pub set_scroll_meta: [f32; 4], // [scroll_y, last_sep_max_y, thumb_top, thumb_bot]
    pub scroll_vis: f32,
    pub rail_act: f32,
    pub subpage_w: f32,
    pub set_sub_dir: i8,
    pub set_sub_u: f32,
    pub set_sub_same_level: bool,
    pub set_sub_exiting_route: Option<NavRoute>,
    pub adjust_w: f32,
    pub takeover_w: f32,
    pub slider_norm: f32,
    pub expanded_phone_idx: Option<usize>,
    pub phone_expand_s: f32,
    pub phone_inline_action: usize,
    pub phone_inline_action_s: f32,

    // Lifecycle & status notice
    pub status_notice: StackStr<64>,
    pub lifecycle: SystemLifecycleUiState,
    /// Active Step-3 pure-obsidian lifecycle overlay (`Idle` whenever Reverse is active!).
    pub lifecycle_op_visible: LifecycleOpState,

    // Cohesive domain sub-snapshots
    pub reverse: ReverseFrameState,
    pub carplay: CarPlayFrameState,
    pub boot_veil: BootVeilFrameState,
    pub pairing: PairingFrameState,
    pub confirm: ConfirmFrameState,
    pub audio: AudioFrameState,
    pub volume: VolumeFrameState,
    pub map: MapFrameState,
    pub vehicle: VehicleFrameState,
    pub vehicle_3d: Vehicle3dFrame,
    pub warnings: ActiveWarningsSnapshot,
    pub clock: ClockFrameState,
}

impl Default for KodoFrameState {
    fn default() -> Self {
        Self {
            time_s: 0.0,
            awake: true,
            wake: 1.0,
            wake_reveal_u: 1.0,
            wake_text: 1.0,
            night_scrim_alpha: 0.0,
            screen_curtain: 0.0,
            screen: Screen::Home,
            prev_screen: Screen::Home,
            screen_w: [1.0, 0.0, 0.0],
            maps_w: 0.0,
            vehicle_w: 0.0,
            standby_w: 0.0,
            day_w: 0.0,
            effective_day_mode: false,
            cam_z: 1.0,
            cam_vel: 0.0,
            cam_pose: [0.0; 4],
            col_a: [0.22, 0.56, 0.42],
            col_b: [0.12, 0.30, 0.28],
            pose_cp: Pose3D::default(),
            pose_home: Pose3D::default(),
            pose_set_rail: Pose3D::default(),
            pose_set_pane: Pose3D::default(),
            pose_fm: Pose3D::default(),
            pose_maps: Pose3D::default(),
            pose_vehicle: Pose3D::default(),
            pose_standby: Pose3D::default(),
            focus_pos: [400.0, 236.0],
            ripple: 0.0,
            cp_wave: 2.0,
            home_idx: 0,
            home_scroll: 0.0,
            home_scroll_vel: 0.0,
            dot_pos: [0.0, 0.0],
            bg_weights: [1.0, 0.0, 0.0, 0.0, 0.0],
            glyph_a: [[0.0; 2]; MORPH_N + 1],
            glyph_b: [[0.0; 2]; MORPH_N + 1],
            boot_auto_launch_armed: true,
            nav_route: NavRoute::Home,
            nav_depth: 1,
            set_zone: SettingsZone::Rail,
            set_cat_idx: 0,
            set_row_idx: 0,
            set_scroll_y: 0.0,
            cat_x: settings_cat_x(0, SETTINGS_CATS.len()),
            row_screen_y: SET_ROW_TOP,
            set_scroll_meta: [0.0, 0.0, 166.0, 260.0],
            scroll_vis: 0.0,
            rail_act: 1.0,
            subpage_w: 0.0,
            set_sub_dir: 0,
            set_sub_u: 1.0,
            set_sub_same_level: false,
            set_sub_exiting_route: None,
            adjust_w: 0.0,
            takeover_w: 0.0,
            slider_norm: 0.50,
            expanded_phone_idx: None,
            phone_expand_s: 0.0,
            phone_inline_action: 0,
            phone_inline_action_s: 0.0,
            status_notice: StackStr::new(),
            lifecycle: SystemLifecycleUiState::default(),
            lifecycle_op_visible: LifecycleOpState::Idle,
            reverse: ReverseFrameState::default(),
            carplay: CarPlayFrameState::default(),
            boot_veil: BootVeilFrameState::default(),
            pairing: PairingFrameState::default(),
            confirm: ConfirmFrameState::default(),
            audio: AudioFrameState::default(),
            volume: VolumeFrameState::default(),
            map: MapFrameState::default(),
            vehicle: VehicleFrameState::default(),
            vehicle_3d: Vehicle3dFrame::default(),
            warnings: ActiveWarningsSnapshot::default(),
            clock: ClockFrameState::default(),
        }
    }
}

impl KodoFrameState {
    /// True whenever the Sculpted Mazda Crest Boot Veil is visible (`Active` or `140 ms` dissolve).
    #[inline]
    pub const fn boot_veil_visible(&self) -> bool {
        self.boot_veil.visible()
    }

    /// Cohesive alpha multiplier for Plane 6b during an active in-Settings subpage Push/Pop glide.
    #[inline]
    pub fn settings_sub_pane_alpha(&self) -> f32 {
        super::super::settings::settings_sub_pane_alpha_mul(self.set_sub_dir, self.set_sub_u)
    }
}
