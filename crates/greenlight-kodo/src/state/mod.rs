//! Pure-Rust, zero-alloc Kodo Obsidian v1.3 physics, state machine, 3D pose math,
//! 48-point morphing focal glyph, CarPlay Standby / SSP Pairing (#28), Honest Settings IA (#29),
//! and 100% Commander + Touch direct-manipulation engine.

pub mod boot_veil;
mod controls;
pub mod data;
mod devices;
mod frame_sync;
pub mod glyph;
pub mod horizon;
mod input;
mod lifecycle;
mod maps;
pub mod modal_stack;
pub mod nav;
mod navigation;
pub mod pose;
pub mod screen_curtain;
mod settings;
pub mod springs;
mod step;
mod substates;
mod touch;
pub mod transitions;
mod types;
pub mod vehicle;
pub mod vehicle_3d;
pub mod warnings;

#[cfg(test)]
mod tests;

pub use boot_veil::BootVeilState;
pub use data::{
    AUDIO_EQ_UI_ORDER, AUDIO_ROW_NAV_DUCKING, AUDIO_ROW_STARTUP_VOL_CAP, BCM_AUTO_RELOCK_OPTIONS,
    BCM_AUTO_RELOCK_VALUES, BCM_DISTANCE_2STEP_OPTIONS, BCM_DISTANCE_3STEP_OPTIONS,
    BCM_DISTANCE_UNIT_OPTIONS, BCM_DOOR_LOCK_OPTIONS, BCM_HEADLIGHT_SENS_OPTIONS,
    BCM_HEADLIGHT_TIMER_OPTIONS, BCM_HEADLIGHT_TIMER_VALUES, BCM_INTERIOR_DOOR_OPEN_OPTIONS,
    BCM_INTERIOR_DOOR_OPEN_VALUES, BCM_INTERIOR_LIGHT_OPTIONS, BCM_INTERIOR_LIGHT_VALUES,
    BCM_KEYLESS_BEEP_OPTIONS, BCM_KEYLESS_UNLOCK_OPTIONS, BCM_LDWS_SENS_2STEP_OPTIONS,
    BCM_LDWS_SENS_2STEP_VALUES, BCM_LDWS_SENS_3STEP_OPTIONS, BCM_LDWS_SOUND_OPTIONS,
    BCM_LDWS_TIMING_OPTIONS, BCM_LDWS_VOL_OPTIONS, BCM_TEMP_UNIT_OPTIONS, BCM_TURN_VOL_OPTIONS,
    BCM_VOL_OFF_LOW_HIGH_OPTIONS, CARPLAY_PAIRED_START, CARPLAY_ROW_CLEAR_PAIRINGS,
    CARPLAY_ROW_COMMANDER_HOME, CARPLAY_ROW_PAIR_NEW, CARPLAY_STANDBY_PALETTE, CAT_AUDIO,
    CAT_CARPLAY, CAT_DISPLAY, CAT_SYSTEM, DISPLAY_ROW_AUDIO_BREATH, DISPLAY_ROW_AUTO_SCREEN_OFF,
    DISPLAY_ROW_ILLUMINATION, DISPLAY_ROW_NIGHT_TRIM, DISPLAY_ROW_TIME_FORMAT,
    DISPLAY_ROW_TIMEZONE, DISPLAY_ROW_WAKE_FOR_NAV, FM_PRESETS, HOME_ITEMS, HOME_STOP_CARPLAY,
    HOME_STOP_FM, HOME_STOP_MAPS, HOME_STOP_SETTINGS, HOME_STOP_VEHICLE, KodoVehicleState,
    LdwsSensitivityMode, SETTINGS_CATS, SYSTEM_BCM_UI_ORDER, SYSTEM_ROW_BOOT_OPTIONS,
    SYSTEM_ROW_OS_VERSION, SYSTEM_ROW_REBOOT_STOCK, SYSTEM_ROW_STORAGE, SYSTEM_ROW_VIP_LINK,
    SYSTEM_ROW_WIFI_AND_UPDATES, SettingCategoryId, SettingCategorySpec, SettingRowId,
    SliderFormat, StackStr, TONE_OBSIDIAN, TONE_TAKUMI, TONES, TonePalette, USB_AUDIO_PALETTE,
    USB_TRACKS, UsbTrackSpec, VEHICLE_BCM_COUNT, VEHICLE_BCM_UI_ORDER, VehicleSettingsGroup,
    audio_eq_bounds, audio_eq_param_slot, audio_eq_ui_label, build_os_version,
    compute_map_scale_bar, default_settings_cats, format_map_distance_imperial, format_mm_ss,
    format_os_version_label, format_slider_row, format_slider_val, format_slider_value,
    format_ssp_passkey, freq_to_x, get_vol_stream_colors, preset_center_x, settings_cat_index_at_x,
    settings_cat_span, settings_cat_x, settings_cat_y, station_for_freq, tone_palette,
    vehicle_setting_cycle_to_value, vehicle_setting_default_i32, vehicle_setting_key_slot,
    vehicle_setting_ui_label,
};
pub use glyph::{GlyphShape, morph_glyph_into, sample_all_glyphs, sample_glyph};
pub use greenlight_maps::{
    GeoCoord, HudManeuver, PIXELS_PER_TILE, ViewportCamera, fractional_tile_to_geo,
    geo_to_fractional_tile,
};
pub use horizon::{
    BtPairingSession, HorizonState, PairingDismissHold, PairingExitTarget, PairingOrigin,
};
pub use modal_stack::{ModalOpenOutcome, ModalScope, ModalStack, modal_scope};
pub use mzd_protocol::{
    AudioEqDescriptor, AudioEqParam, BodyLightingWipersEvent, CapabilitySupport,
    EnergyEconomyEvent, HalHello, IgnitionState, MaintenanceAction, MaintenanceEvent,
    PowertrainTelemetry, SafetyAdasEvent, UsbUpdateMode, VehicleDynamicsEvent, VehicleGear,
    VehicleSettingDescriptor, VehicleSettingKey, VehicleSettingValue, VehicleWarningsEvent,
};
pub use nav::{NAV_STACK_CAP, NavRoute, NavStack};
pub use pose::{
    ComputedPoses, PERSPECTIVE_PX, PIVOT_X, PIVOT_Y, compute_3d_poses, compute_3d_poses_with_entry,
    compute_3d_poses_with_recede, compute_3d_poses_with_transitions, hinge_pose_x,
    pose_to_mvp_800x480, proj_plane_3d, project_plane_point_800x480,
};
pub use screen_curtain::ScreenCurtainState;
pub use settings::{settings_row_screen_y, settings_row_screen_y_with_layout};
pub use springs::{
    KodoSprings, Spring, WAKE_REVEAL_D, WAKE_REVEAL_K, WAKE_SLEEP_D, WAKE_SLEEP_K, rubber_band,
    smoothstep, step_spring,
};
pub use transitions::{CarPlayTransition, SleepLifecycle};
pub use types::*;
pub use vehicle::*;
pub use vehicle_3d::{
    VEHICLE_3D_SCAN_CYAN_RGB, VEHICLE_3D_SCAN_EMERALD_RGB, VEHICLE_3D_SCAN_INACTIVE_Z,
    VEHICLE_3D_SCAN_Z_END, VEHICLE_3D_SCAN_Z_START, VEHICLE_3D_TIRES_SPIN_RAD_S, Vehicle3dFrame,
    exp_ramp, wrap_angle_delta,
};
pub use warnings::*;

pub(crate) use substates::{
    AudioEngineState, BtStandbyState, CarPlayLaunchState, ConnectingHold, HomeDragAxis,
    MapEngineState, ReverseCameraTracker, ReverseSessionState, UsbPromptTracker, VehicleAppState,
    VolHudDisplaySnapshot, VolumeEngineState, WarningsState,
};
use touch::TouchDrag;
pub(crate) use vehicle_3d::{Vehicle3dRigState, Vehicle3dStepInput, Vehicle3dTargetScene};

#[derive(Clone)]
pub struct KodoEngine {
    frame: KodoFrameState,
    actions: Vec<KodoAction>,
    settings: Vec<SettingCategory>,
    usb_tracks: Vec<UsbTrack>,
    paired_devices: Vec<PairedDeviceUi>,
    glyph_shapes: [GlyphShape; 5],
    pub(crate) springs: KodoSprings,

    // Core screen, theme, and navigation state
    pub(crate) tone: TonePreset,
    pub(crate) day_mode: bool,
    pub(crate) carplay_live: bool,
    pub(crate) live_mode: bool,
    /// True when `>= 2` OEM `Vehicle` groups are non-empty (`Vehicle` root shows group rows).
    pub(crate) vehicle_group_mode: bool,
    pub(crate) sleep: SleepLifecycle,
    pub(crate) screen_curtain: ScreenCurtainState,
    pub(crate) screen: Screen,
    pub(crate) prev_screen: Screen,
    pub(crate) nav_stack: NavStack,
    pub(crate) boot_veil: BootVeilState,
    pub(crate) home_idx: usize,
    pub(crate) home_drag: HomeDragAxis,
    pub(crate) horizon: HorizonState,
    pub(crate) dev_idx: usize,
    pub(crate) modals: ModalStack,
    pub(crate) status_notice: StackStr<64>,
    pub(crate) status_notice_timer: f32,
    pub(crate) lifecycle: SystemLifecycleUiState,
    pub(crate) ripple_energy: f32,
    pub(crate) cp_wave: f32,
    pub(crate) night_scrim_alpha: f32,

    // Settings navigation & capability-gated OEM buffers
    pub(crate) set_zone: SettingsZone,
    pub(crate) set_cat_idx: usize,
    pub(crate) set_row_idx: usize,
    pub(crate) set_scroll_idx: usize,
    pub(crate) set_scroll_inertia_vy: f32,
    carplay_status_text: StackStr<48>,
    system_storage_text: StackStr<48>,
    system_os_text: StackStr<48>,
    system_vip_text: StackStr<48>,
    vehicle_state: KodoVehicleState,
    vehicle_rows_scratch: Vec<SettingRow>,
    pub(crate) vehicle_group_rows: [Vec<SettingRow>; VehicleSettingsGroup::COUNT],
    pub(crate) dev: DevSettingsState,
    pub(crate) wifi_rows: Vec<SettingRow>,
    pub(crate) dev_rows: Vec<SettingRow>,

    // Cohesive domain sub-controllers (all `Copy`, zero per-frame allocation)
    pub(crate) reverse: ReverseSessionState,
    pub(crate) cp_launch: CarPlayLaunchState,
    pub(crate) bt: BtStandbyState,
    pub(crate) usb_prompts: UsbPromptTracker,
    pub(crate) vehicle_app: VehicleAppState,
    pub(crate) vehicle_3d: Vehicle3dRigState,
    pub(crate) warnings: WarningsState,
    pub(crate) audio: AudioEngineState,
    pub(crate) vol: VolumeEngineState,
    pub(crate) map: MapEngineState,

    // Active touch direct-manipulation state
    pub(crate) drag: Option<TouchDrag>,
}

impl Default for KodoEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl KodoEngine {
    /// Initializes the Kodo Obsidian v1.3 engine for desktop simulator/preview, pre-allocating
    /// all tables, action ring, and 48-point focal glyph geometry so `step()` and `handle_input()`
    /// perform zero heap allocations.
    pub fn new() -> Self {
        let glyph_shapes = sample_all_glyphs();
        let springs = KodoSprings::new();
        let settings = default_settings_cats();
        let usb_tracks: Vec<UsbTrack> = USB_TRACKS.iter().map(|s| s.to_track()).collect();
        let mut paired_devices = Vec::with_capacity(MAX_PAIRED_DEVICES_UI);
        paired_devices.push(PairedDeviceUi::new("Wireless CarPlay", true, false));

        let mut engine = Self {
            frame: KodoFrameState::default(),
            actions: Vec::with_capacity(64),
            settings,
            usb_tracks,
            paired_devices,
            glyph_shapes,
            springs,
            tone: TonePreset::Adaptive,
            day_mode: false,
            carplay_live: true,
            live_mode: false,
            vehicle_group_mode: false,
            sleep: SleepLifecycle::default(),
            screen_curtain: ScreenCurtainState::default(),
            screen: Screen::Home,
            prev_screen: Screen::Home,
            nav_stack: NavStack::new(),
            boot_veil: BootVeilState::Unarmed,
            home_idx: 0,
            home_drag: HomeDragAxis::None,
            horizon: HorizonState::Closed,
            dev_idx: 0,
            modals: ModalStack::new(),
            status_notice: StackStr::new(),
            status_notice_timer: 0.0,
            lifecycle: SystemLifecycleUiState::default(),
            ripple_energy: 0.0,
            cp_wave: 2.0,
            night_scrim_alpha: 0.0,
            set_zone: SettingsZone::Rail,
            set_cat_idx: 0,
            set_row_idx: 0,
            set_scroll_idx: 0,
            set_scroll_inertia_vy: 0.0,
            carplay_status_text: StackStr::from_str_trunc("Connected · 60 FPS"),
            system_storage_text: StackStr::from_str_trunc("Temporary · RAM Only"),
            system_os_text: format_os_version_label(build_os_version()),
            system_vip_text: StackStr::from_str_trunc("Offline"),
            vehicle_state: KodoVehicleState::default(),
            vehicle_rows_scratch: Vec::with_capacity(32),
            vehicle_group_rows: [
                Vec::with_capacity(12),
                Vec::with_capacity(12),
                Vec::with_capacity(12),
                Vec::with_capacity(12),
                Vec::with_capacity(12),
            ],
            dev: DevSettingsState::default(),
            wifi_rows: Vec::with_capacity(5),
            dev_rows: Vec::with_capacity(3),
            reverse: ReverseSessionState::default(),
            cp_launch: CarPlayLaunchState::default(),
            bt: BtStandbyState::default(),
            usb_prompts: UsbPromptTracker::default(),
            vehicle_app: VehicleAppState::default(),
            vehicle_3d: Vehicle3dRigState::new(true),
            warnings: WarningsState::default(),
            audio: AudioEngineState::default(),
            vol: VolumeEngineState::default(),
            map: MapEngineState::default(),
            drag: None,
        };

        let os_text = engine.system_os_text;
        if let Some(r) = engine.find_setting_row_mut(SettingRowId::SystemOsVersion) {
            r.kind = SettingKind::Info {
                val: RowText::Dynamic(os_text),
            };
        }
        engine.rebuild_carplay_settings_rows();
        engine.rebuild_wifi_settings_rows();
        engine.rebuild_dev_settings_rows();
        let poses = compute_3d_poses(&engine.springs);
        engine.sync_frame_from_state(poses, 0.0);
        engine
    }

    /// Initializes the Kodo Obsidian v1.3 engine with 100% honest live automotive defaults (#28 & #29).
    pub fn new_live() -> Self {
        let mut engine = Self::new();
        engine.live_mode = true;
        engine.carplay_live = false;
        engine.cp_launch.video_ready = false;
        engine.springs.cp_bg_vis.snap(0.0);
        engine.paired_devices.clear();
        engine.bt.carplay_device_name.clear();
        engine.carplay_status_text.set_trunc("Standby · MFi Ready");
        engine.bt.standby_mode = StandbyMode::Pairing;
        engine.usb_tracks.clear();
        engine.audio.usb_drive_state = UsbDriveState::Unplugged;
        engine.audio.usb_playing = false;
        engine.reverse.steer_deg = 0.0;
        engine.reverse.has_live_steering = false;
        engine.reverse.camera = ReverseCameraTracker::Lost;
        engine.springs.steer.snap(0.0);
        engine.frame.carplay.live = false;
        engine.frame.carplay.bg_vis = 0.0;
        engine.frame.reverse.steer_deg = 0.0;
        engine.frame.reverse.has_live_steering = false;
        engine.frame.reverse.camera = ReverseCameraReadiness::NoSignalIdle;
        engine.frame.audio.usb_playing = false;
        engine.frame.audio.usb_drive_state = UsbDriveState::Unplugged;
        engine.frame.clock.outside_temp_f = None;
        engine.frame.clock.valid = false;
        engine.frame.clock.date_label.clear();
        // Fail closed in live automotive mode until `KodoGlesHost` confirms a 16-bit depth buffer.
        engine.vehicle_3d.set_has_depth_buffer(false);
        engine.frame.vehicle_3d.has_depth_buffer = false;
        let os_text = engine.system_os_text;
        if let Some(r) = engine.find_setting_row_mut(SettingRowId::SystemOsVersion) {
            r.kind = SettingKind::Info {
                val: RowText::Dynamic(os_text),
            };
        }
        engine.rebuild_carplay_settings_rows();
        engine.rebuild_wifi_settings_rows();
        engine.rebuild_dev_settings_rows();
        let poses = compute_3d_poses(&engine.springs);
        engine.sync_frame_from_state(poses, 0.0);
        engine.actions.clear();
        engine
    }

    /// Arm the zero-flash cold-boot obsidian state (`wake = 0.0`, pure `#000000` Frame 0 scanout
    /// while the LVDS backlight is held off) for `#43` Milestone #2.
    pub fn arm_cold_boot_reveal(&mut self) {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            return;
        }
        self.sleep.arm_cold_boot_reveal();
        self.springs.wake.snap(0.0);
        self.sync_frame_immediate();
    }

    /// Release the cold-boot hold right after Frame-0 VSYNC (synchronized with backlight lift)
    /// to run the cohesive `520 ms` 4-stage First Breath reveal (`wake: 0.0 -> 1.0`, zero overshoot).
    pub fn begin_cold_boot_reveal(&mut self) {
        if self.reverse.hw_engaged || self.screen == Screen::Reverse {
            self.sleep.begin_cold_boot_reveal(true, self.springs.wake.v);
            self.springs.wake.snap(1.0);
            self.sync_frame_immediate();
            return;
        }
        self.sleep
            .begin_cold_boot_reveal(false, self.springs.wake.v);
        self.boot_veil.consume();
        self.springs.wake.k = WAKE_REVEAL_K;
        self.springs.wake.d = WAKE_REVEAL_D;
        self.springs.wake.target = 1.0;
        self.sync_frame_immediate();
    }

    pub fn is_cold_boot_reveal_armed(&self) -> bool {
        self.sleep.is_cold_boot_reveal_armed()
    }

    /// Enter `BootVeilState::Active` immediately (`wake = 1.0`, `t_veil = 0.0`, zero Home flash),
    /// strictly guarded by one-shot `BootVeilState`.
    pub(crate) fn activate_boot_veil_now(&mut self) {
        if !self.boot_veil.activate() {
            return;
        }
        self.cp_launch.transition.clear_boot_veil_flag();
        self.sleep.snap_settled_awake();
        self.springs.wake.snap(1.0);
        self.springs.home_w.snap(1.0);
        self.sync_frame_immediate();
    }

    /// Arm the Sculpted Mazda Crest Boot Veil strictly ONCE on cold boot when eligible.
    pub fn try_arm_boot_veil(&mut self) -> bool {
        if self.boot_veil.is_consumed()
            || self.reverse.hw_engaged
            || self.screen != Screen::Home
            || !self.cp_launch.boot_auto_launch_armed
            || self.paired_devices.is_empty()
            || self.carplay_live
            || self.bt.pairing.is_active()
            || self.modals.is_open()
            || self.is_lifecycle_op_blocking_input()
        {
            return false;
        }
        self.activate_boot_veil_now();
        true
    }

    /// Dismiss an active Sculpted Mazda Crest Boot Veil smoothly into Home.
    pub fn dismiss_boot_veil_if_active(&mut self, disarm_auto_launch: bool) {
        if self.boot_veil.is_active() {
            self.dismiss_boot_veil_to_home(disarm_auto_launch, false);
            self.sync_frame_immediate();
        }
    }

    /// Arm Door-Open Stealth Pre-Wake so transitioning `awake: false -> true` opens directly onto
    /// the Sculpted Mazda Crest Boot Veil with `t_veil = 0.0` (if still eligible at ACC ON).
    pub fn arm_boot_veil_for_wake(&mut self) {
        if !self.paired_devices.is_empty()
            && self.cp_launch.boot_auto_launch_armed
            && !self.carplay_live
        {
            self.boot_veil.arm_for_wake();
        }
    }

    pub fn is_boot_veil_active(&self) -> bool {
        self.boot_veil.is_active()
    }

    pub fn boot_veil_phase(&self) -> BootVeilPhase {
        self.boot_veil.phase()
    }

    pub fn boot_veil_state(&self) -> BootVeilState {
        self.boot_veil
    }

    pub fn sleep_lifecycle(&self) -> SleepLifecycle {
        self.sleep
    }

    pub fn horizon_state(&self) -> HorizonState {
        self.horizon
    }

    pub fn carplay_transition(&self) -> CarPlayTransition {
        self.cp_launch.transition
    }

    /// Bottom-right Boot Veil paired target device name (falls back to `"Connecting…"`).
    pub fn boot_veil_device_label(&self) -> &str {
        let cp_name = self.bt.carplay_device_name.as_str().trim();
        if !cp_name.is_empty() {
            return cp_name;
        }
        if let Some(idx) = self.primary_display_device_index()
            && let Some(dev) = self.paired_devices.get(idx)
        {
            let name = dev.name.as_str().trim();
            if !name.is_empty() {
                return name;
            }
        }
        "Connecting…"
    }

    /// Begin the smooth `140 ms` (`scale 1.00 -> 0.96`, `alpha 1.0 -> 0.0`) Boot Veil dissolve.
    pub(crate) fn dismiss_boot_veil_to_home(
        &mut self,
        disarm_auto_launch: bool,
        swallow_touch: bool,
    ) {
        if disarm_auto_launch {
            self.cp_launch.boot_auto_launch_armed = false;
            self.cp_launch.pending_foreground = false;
        }
        if self.boot_veil.begin_exit_to_home(swallow_touch) {
            self.cp_launch.transition.clear_boot_veil_flag();
            self.sleep.snap_settled_awake();
            self.springs.wake.snap(1.0);
        }
    }

    /// Immediately clear the Boot Veil (`Consumed`, `alpha = 0.0`) for blocking modals/Reverse/sleep.
    pub(crate) fn cancel_boot_veil_immediate(&mut self) {
        self.boot_veil.cancel_immediate();
        self.cp_launch.transition.clear_boot_veil_flag();
    }

    /// Queue seamless foreground CarPlay entry strictly once the first real video IDR binds.
    pub fn arm_pending_carplay_foreground(&mut self) {
        self.cp_launch.pending_foreground = true;
        self.sync_frame_immediate();
    }

    /// Cancel any queued video-ready CarPlay foreground launch.
    pub fn clear_pending_carplay_foreground(&mut self) {
        if self.cp_launch.pending_foreground {
            self.cp_launch.pending_foreground = false;
            self.sync_frame_immediate();
        }
    }

    pub fn is_pending_carplay_foreground(&self) -> bool {
        self.cp_launch.pending_foreground
    }

    /// Returns the currently latched Volume HUD stream while the slider is visible.
    #[inline]
    pub fn latched_vol_stream(&self) -> Option<AudioStream> {
        if self.vol.phase == VolHudPhase::Hidden {
            None
        } else {
            self.vol.latched_stream
        }
    }

    pub fn paired_devices(&self) -> &[PairedDeviceUi] {
        &self.paired_devices
    }

    pub fn frame(&self) -> &KodoFrameState {
        &self.frame
    }

    #[inline]
    pub fn nav_stack(&self) -> &NavStack {
        &self.nav_stack
    }

    #[inline]
    pub fn nav_route(&self) -> NavRoute {
        self.nav_stack.top()
    }

    pub fn drain_actions(&mut self) -> impl Iterator<Item = KodoAction> + '_ {
        self.actions.drain(..)
    }

    pub fn settings_cats(&self) -> &[SettingCategory] {
        &self.settings
    }

    pub fn home_items(&self) -> &'static [HomeItemSpec] {
        &HOME_ITEMS
    }

    pub fn fm_presets(&self) -> &'static [FmPreset] {
        &FM_PRESETS
    }

    pub fn usb_tracks(&self) -> &[UsbTrack] {
        &self.usb_tracks
    }

    pub fn tone(&self) -> TonePreset {
        self.tone
    }

    pub fn active_audio_stream(&self) -> AudioStream {
        self.vol.active_stream
    }

    pub fn hw_reverse_engaged(&self) -> bool {
        self.reverse.hw_engaged
    }

    pub fn is_in_reverse(&self) -> bool {
        self.screen == Screen::Reverse || self.reverse.hw_engaged
    }

    pub fn live_rds(&self) -> Option<&LiveRdsOverlay> {
        self.audio.live_rds.as_ref()
    }

    pub fn vehicle_telemetry(&self) -> &KodoVehicleTelemetry {
        &self.vehicle_app.tel
    }

    pub fn vehicle_telemetry_mut(&mut self) -> &mut KodoVehicleTelemetry {
        &mut self.vehicle_app.tel
    }

    /// Record whether the active GL/EGL host allocated a hardware depth buffer (`depth_bits >= 16`).
    /// When false, the 3D vehicle renderer falls back cleanly to 2D art rather than corrupting
    /// occlusion.
    pub fn set_has_depth_buffer(&mut self, available: bool) {
        self.vehicle_3d.set_has_depth_buffer(available);
        self.frame.vehicle_3d.has_depth_buffer = available;
    }

    /// True when the active vehicle is equipped with i-ELOOP (`0x0148 REGEN_Types == 2`).
    #[inline]
    pub fn vehicle_has_ieloop(&self) -> bool {
        self.vehicle_app.tel.ieloop_equipped()
    }

    /// Ensure `vehicle_app.tab` is valid for the vehicle's equipment (never sits on hidden `i-ELOOP`).
    pub(crate) fn ensure_valid_vehicle_tab(&mut self, snap_spring: bool) {
        let has_ieloop = self.vehicle_has_ieloop();
        if !has_ieloop && self.vehicle_app.tab == VehicleTab::IEloop {
            self.vehicle_app.tab = VehicleTab::Maintenance;
            self.vehicle_app.action_idx = 0;
            self.vehicle_app.maint_editing = false;
            self.vehicle_app.maint_adjusting = false;
            if matches!(self.nav_stack.top(), NavRoute::Vehicle(VehicleTab::IEloop)) {
                self.nav_stack
                    .replace_top(NavRoute::Vehicle(VehicleTab::Maintenance));
            }
        }
        let tx = crate::layout::vehicle_tab_x_for(self.vehicle_app.tab.index(), has_ieloop);
        if snap_spring {
            self.springs.vehicle_tab_x.snap(tx);
        } else {
            self.springs.vehicle_tab_x.target = tx;
        }
    }

    pub(crate) fn push_action(&mut self, action: KodoAction) {
        if self.actions.len() < self.actions.capacity() {
            self.actions.push(action);
        }
    }
}
