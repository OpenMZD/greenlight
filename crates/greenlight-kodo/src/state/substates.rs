//! Cohesive, zero-allocation `Copy` domain sub-controllers owned by [`super::KodoEngine`].
//!
//! Each sub-controller encapsulates one orthogonal automotive subsystem with clean typed states
//! (`ReverseCameraTracker`, `HomeDragAxis`, `CarPlayTransition`, `BtPairingSession`) so
//! `KodoEngine` has zero god-bag boolean proliferation and `KodoEngine::new()` stays concise.

use greenlight_maps::HudManeuver;
use mzd_protocol::{BodyLightingWipersEvent, SafetyAdasEvent, VehicleWarningsEvent};

use super::data::StackStr;
use super::horizon::BtPairingSession;
use super::transitions::CarPlayTransition;
use super::vehicle::{EconomyChartView, KodoVehicleTelemetry};
use super::vehicle_3d::Vehicle3dTargetScene;
use super::warnings::{
    ActiveWarningsSnapshot, WarningId, build_active_warnings_snapshot, compute_active_warning_mask,
};
use super::{
    AudioSource, AudioStream, CarPlayReturnTarget, CarPlaySessionIdentity, FmMode, LiveRdsOverlay,
    MAX_PAIRED_DEVICES_UI, MapGuidanceUiState, MapOrientation, REVERSE_ENTRY_TRANSITION_SECS,
    REVERSE_WARMUP_TIMEOUT_SECS, ReverseCameraReadiness, ReverseExitPhase, Screen, StandbyMode,
    UsbDriveState, UsbOsBundleUi, VehicleTab, VehicleZone, VolHudPhase,
};

/// Active finger drag axis on Home (`None`, horizontal carousel scrub, or vertical Device Horizon dive).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum HomeDragAxis {
    #[default]
    None,
    Horizontal,
    VerticalDive,
}

impl HomeDragAxis {
    #[inline]
    pub(crate) const fn is_horizontal(self) -> bool {
        matches!(self, Self::Horizontal)
    }

    #[inline]
    pub(crate) const fn is_vertical_dive(self) -> bool {
        matches!(self, Self::VerticalDive)
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        *self = Self::None;
    }
}

/// Typed ADV7182 backup camera signal & warm-up/fade timer tracker inside `KodoEngine`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ReverseCameraTracker {
    /// Camera signal locked; `fade_elapsed_s` advances `0.0 -> REVERSE_ENTRY_TRANSITION_SECS`.
    Locked { fade_elapsed_s: f32 },
    /// Camera signal warming up; `elapsed_s` advances up to `REVERSE_WARMUP_TIMEOUT_SECS + 1.0`.
    WarmingUp { elapsed_s: f32 },
    /// Camera signal absent / timed out without warm-up active.
    Lost,
}

impl Default for ReverseCameraTracker {
    fn default() -> Self {
        Self::Locked {
            fade_elapsed_s: 0.0,
        }
    }
}

impl ReverseCameraTracker {
    #[inline]
    pub(crate) const fn is_live(self) -> bool {
        matches!(self, Self::Locked { .. })
    }

    #[inline]
    pub(crate) const fn is_warming_up_raw(self) -> bool {
        matches!(self, Self::WarmingUp { .. })
    }

    #[inline]
    pub(crate) fn is_warmup_active(self, is_rev: bool) -> bool {
        is_rev
            && matches!(
                self,
                Self::WarmingUp { elapsed_s } if elapsed_s <= REVERSE_WARMUP_TIMEOUT_SECS
            )
    }

    #[inline]
    pub(crate) const fn fade_elapsed_s(self) -> f32 {
        match self {
            Self::Locked { fade_elapsed_s } => fade_elapsed_s,
            Self::WarmingUp { .. } | Self::Lost => 0.0,
        }
    }

    #[inline]
    pub(crate) fn step(&mut self, is_rev: bool, dt: f32) {
        if is_rev {
            match self {
                Self::Locked { fade_elapsed_s } => {
                    *fade_elapsed_s = (*fade_elapsed_s + dt).min(REVERSE_ENTRY_TRANSITION_SECS);
                }
                Self::WarmingUp { elapsed_s } => {
                    *elapsed_s = (*elapsed_s + dt).min(REVERSE_WARMUP_TIMEOUT_SECS + 1.0);
                }
                Self::Lost => {}
            }
        } else {
            self.reset_timers();
        }
    }

    #[inline]
    pub(crate) fn reset_timers(&mut self) {
        match self {
            Self::Locked { fade_elapsed_s } => *fade_elapsed_s = 0.0,
            Self::WarmingUp { elapsed_s } => *elapsed_s = 0.0,
            Self::Lost => {}
        }
    }

    #[inline]
    pub(crate) fn snap_fade_complete(&mut self) {
        if let Self::Locked { fade_elapsed_s } = self {
            *fade_elapsed_s = REVERSE_ENTRY_TRANSITION_SECS;
        }
    }

    #[inline]
    pub(crate) fn to_frame_readiness(
        self,
        is_rev: bool,
        hold_black: bool,
    ) -> ReverseCameraReadiness {
        match self {
            Self::Locked { .. } => ReverseCameraReadiness::Live,
            Self::WarmingUp { elapsed_s } => {
                if !is_rev {
                    ReverseCameraReadiness::NoSignalIdle
                } else if elapsed_s <= REVERSE_WARMUP_TIMEOUT_SECS {
                    ReverseCameraReadiness::WarmingUp { hold_black }
                } else {
                    ReverseCameraReadiness::Unavailable
                }
            }
            Self::Lost => {
                if !is_rev {
                    ReverseCameraReadiness::NoSignalIdle
                } else {
                    ReverseCameraReadiness::Unavailable
                }
            }
        }
    }
}

/// Reverse gear, cold-reverse boot fast path, camera signal, steering, and exit dissolve state.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReverseSessionState {
    pub(crate) hw_engaged: bool,
    pub(crate) cold_boot: bool,
    pub(crate) had_lock_this_session: bool,
    pub(crate) has_live_steering: bool,
    pub(crate) steer_deg: f32,
    pub(crate) camera: ReverseCameraTracker,
    pub(crate) exit_phase: ReverseExitPhase,
    pub(crate) exit_elapsed_s: f32,
}

impl Default for ReverseSessionState {
    fn default() -> Self {
        Self {
            hw_engaged: false,
            cold_boot: false,
            had_lock_this_session: false,
            has_live_steering: true,
            steer_deg: -14.0,
            camera: ReverseCameraTracker::default(),
            exit_phase: ReverseExitPhase::Idle,
            exit_elapsed_s: 0.0,
        }
    }
}

/// Boot auto-launch latch, explicit CarPlay launch, IDR video readiness, and rack-focus transition.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CarPlayLaunchState {
    pub(crate) boot_auto_launch_armed: bool,
    pub(crate) explicit_launch_pending: bool,
    pub(crate) pending_foreground: bool,
    pub(crate) video_ready: bool,
    pub(crate) transition: CarPlayTransition,
    pub(crate) return_target: CarPlayReturnTarget,
    /// Pre-departure native 3D vehicle scene latched before `prepare_screen_departure` /
    /// `sync_nav_stack_for_screen` mutate `horizon` or `nav_stack` on entry to `Screen::CarPlay`.
    pub(crate) enter_vehicle_3d_scene: Option<Vehicle3dTargetScene>,
}

impl Default for CarPlayLaunchState {
    fn default() -> Self {
        Self {
            boot_auto_launch_armed: true,
            explicit_launch_pending: false,
            pending_foreground: false,
            video_ready: true,
            transition: CarPlayTransition::Idle,
            return_target: CarPlayReturnTarget::default(),
            enter_vehicle_3d_scene: None,
        }
    }
}

/// Bounded UI handoff hold tracking a connecting or freshly paired phone across BT ACL drops
/// and initial Wi-Fi CarPlay negotiation with zero heap allocations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ConnectingHold {
    pub(crate) mac: StackStr<18>,
    pub(crate) name: StackStr<32>,
    pub(crate) remaining_s: f32,
    pub(crate) seen_in_paired_list: bool,
}

impl ConnectingHold {
    #[inline]
    pub(crate) const fn new(
        mac: StackStr<18>,
        name: StackStr<32>,
        remaining_s: f32,
        seen_in_paired_list: bool,
    ) -> Self {
        Self {
            mac,
            name,
            remaining_s,
            seen_in_paired_list,
        }
    }
}

/// Paired phone Standby, Bluetooth pairing session, connecting handoff hold, and inline phone row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BtStandbyState {
    pub(crate) carplay_device_name: StackStr<32>,
    pub(crate) session_identity: CarPlaySessionIdentity,
    pub(crate) paired_device_macs: [StackStr<18>; MAX_PAIRED_DEVICES_UI],
    pub(crate) preferred_primary_mac: StackStr<18>,
    pub(crate) preferred_primary_name: StackStr<32>,
    pub(crate) carplay_fault: Option<StackStr<64>>,
    pub(crate) standby_mode: StandbyMode,
    pub(crate) standby_row_idx: usize,
    pub(crate) pairing_origin_screen: Screen,
    pub(crate) standby_wait_elapsed_s: f32,
    pub(crate) pairing: BtPairingSession,
    pub(crate) pairing_dismiss: super::PairingDismissHold,
    pub(crate) adapter_name: StackStr<32>,
    pub(crate) connecting_hold: Option<ConnectingHold>,
    pub(crate) just_paired_hint: bool,
    pub(crate) expanded_phone_idx: Option<usize>,
    pub(crate) expanded_phone_name: StackStr<32>,
    pub(crate) phone_inline_action: usize,
}

impl Default for BtStandbyState {
    fn default() -> Self {
        Self {
            carplay_device_name: StackStr::from_str_trunc("Wireless CarPlay"),
            session_identity: CarPlaySessionIdentity::Unknown,
            paired_device_macs: [StackStr::new(); MAX_PAIRED_DEVICES_UI],
            preferred_primary_mac: StackStr::new(),
            preferred_primary_name: StackStr::new(),
            carplay_fault: None,
            standby_mode: StandbyMode::DeviceList,
            standby_row_idx: 0,
            pairing_origin_screen: Screen::Home,
            standby_wait_elapsed_s: 0.0,
            pairing: BtPairingSession::Idle,
            pairing_dismiss: super::PairingDismissHold::None,
            adapter_name: StackStr::from_str_trunc("Mazda Greenlight"),
            connecting_hold: None,
            just_paired_hint: false,
            expanded_phone_idx: None,
            expanded_phone_name: StackStr::new(),
            phone_inline_action: 0,
        }
    }
}

/// Passive Ed25519 USB Key & Layer-1 USB OS Bundle prompt dismissal state.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct UsbPromptTracker {
    pub(crate) key_prompt_dismissed: bool,
    pub(crate) last_key_present: bool,
    pub(crate) os_bundle: Option<UsbOsBundleUi>,
    pub(crate) os_bundle_dismissed_fp: Option<StackStr<64>>,
}

/// Native Kodo Vehicle App UI focus, Maintenance drill-down editor, and live telemetry model.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VehicleAppState {
    pub(crate) tab: VehicleTab,
    pub(crate) zone: VehicleZone,
    pub(crate) action_idx: usize,
    pub(crate) eco_chart_view: EconomyChartView,
    pub(crate) maint_focus_row: usize,
    pub(crate) maint_editing: bool,
    pub(crate) maint_edit_row: usize,
    pub(crate) maint_adjusting: bool,
    pub(crate) maint_reset_wave: f32,
    pub(crate) tel: KodoVehicleTelemetry,
}

impl Default for VehicleAppState {
    fn default() -> Self {
        Self {
            tab: VehicleTab::Maintenance,
            zone: VehicleZone::Tabs,
            action_idx: 0,
            eco_chart_view: EconomyChartView::Skyline15Min,
            maint_focus_row: 0,
            maint_editing: false,
            maint_edit_row: 0,
            maint_adjusting: false,
            maint_reset_wave: 0.0,
            tel: KodoVehicleTelemetry::default(),
        }
    }
}

/// Read-only Vehicle Warnings (`0x0022`, `0x001B`, `0x001A`) cache, ack bitset & List/Detail cursor.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WarningsState {
    pub(crate) raw_vehicle: VehicleWarningsEvent,
    pub(crate) raw_safety_adas: SafetyAdasEvent,
    pub(crate) raw_body_lighting: BodyLightingWipersEvent,
    pub(crate) active_mask: u64,
    pub(crate) critical_acked_mask: u64,
    pub(crate) ignition_run_observed: bool,
    pub(crate) critical_ack_reset_on_next_run: bool,
    pub(crate) list_idx: usize,
    pub(crate) list_scroll_top: usize,
    pub(crate) detail_id: Option<WarningId>,
}

impl WarningsState {
    #[inline]
    pub(crate) fn recompute_mask(&mut self) -> u64 {
        let next = compute_active_warning_mask(
            &self.raw_vehicle,
            &self.raw_safety_adas,
            &self.raw_body_lighting,
        );
        self.active_mask = next;
        self.critical_acked_mask &= next;
        next
    }

    #[inline]
    pub(crate) fn snapshot(&self) -> ActiveWarningsSnapshot {
        build_active_warnings_snapshot(
            self.active_mask,
            self.list_idx,
            self.list_scroll_top,
            self.detail_id,
        )
    }

    #[inline]
    pub(crate) fn clear_all(&mut self) {
        *self = Self::default();
    }
}

/// Native FM Radio & USB Audio source, frequency, playback, and live RDS overlay state.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AudioEngineState {
    pub(crate) source: AudioSource,
    pub(crate) usb_drive_state: UsbDriveState,
    pub(crate) fm_tuner_available: bool,
    pub(crate) fm_mode: FmMode,
    pub(crate) preset_idx: usize,
    pub(crate) tuned_freq: f32,
    pub(crate) usb_idx: usize,
    pub(crate) usb_playing: bool,
    pub(crate) external_audio_rms: Option<f32>,
    pub(crate) live_rds: Option<LiveRdsOverlay>,
}

impl Default for AudioEngineState {
    fn default() -> Self {
        Self {
            source: AudioSource::Fm,
            usb_drive_state: UsbDriveState::Ready,
            fm_tuner_available: true,
            fm_mode: FmMode::Presets,
            preset_idx: 2,
            tuned_freq: 91.5,
            usb_idx: 0,
            usb_playing: true,
            external_audio_rms: None,
            live_rds: None,
        }
    }
}

/// Displayed Volume HUD level/mute snapshot while `vol_phase != VolHudPhase::Hidden`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VolHudDisplaySnapshot {
    pub level: u8,
    pub remembered_norm: f32,
    pub muted: bool,
}

/// Multi-stream volume, Sculpted Right Crescent Volume HUD, adaptive pearl luma, and call timer state.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VolumeEngineState {
    pub(crate) active_stream: AudioStream,
    pub(crate) latched_stream: Option<AudioStream>,
    pub(crate) hud_stream: Option<AudioStream>,
    pub(crate) hud_display: Option<VolHudDisplaySnapshot>,
    pub(crate) music: u8,
    pub(crate) remembered_music: u8,
    pub(crate) nav: u8,
    pub(crate) phone: u8,
    pub(crate) music_muted: bool,
    pub(crate) phase: VolHudPhase,
    pub(crate) anim_t: f32,
    pub(crate) timer: f32,
    pub(crate) impulse: f32,
    pub(crate) right_edge_luma: Option<u8>,
    pub(crate) pearl_active: bool,
    pub(crate) call_elapsed_s: Option<f32>,
    pub(crate) external_call_secs: Option<u32>,
}

impl Default for VolumeEngineState {
    fn default() -> Self {
        Self {
            active_stream: AudioStream::Music,
            latched_stream: None,
            hud_stream: None,
            hud_display: None,
            music: 24,
            remembered_music: 24,
            nav: 28,
            phone: 30,
            music_muted: false,
            phase: VolHudPhase::Hidden,
            anim_t: 0.0,
            timer: 0.0,
            impulse: 0.0,
            right_edge_luma: None,
            pearl_active: false,
            call_elapsed_s: None,
            external_call_secs: None,
        }
    }
}

/// Zero-allocation Offline Vector Maps camera, GPS fix, pan inertia, and guidance state (#24).
#[derive(Debug, Clone, Copy)]
pub(crate) struct MapEngineState {
    pub(crate) pack_loaded: bool,
    pub(crate) pack_region: StackStr<48>,
    pub(crate) pack_center_lat: f64,
    pub(crate) pack_center_lon: f64,
    pub(crate) gps_valid: bool,
    pub(crate) vehicle_lat: f64,
    pub(crate) vehicle_lon: f64,
    pub(crate) vehicle_heading_deg: f32,
    pub(crate) vehicle_speed_mps: f32,
    pub(crate) pan_lat: f64,
    pub(crate) pan_lon: f64,
    pub(crate) panned: bool,
    pub(crate) dragging: bool,
    pub(crate) pan_vx_px: f32,
    pub(crate) pan_vy_px: f32,
    pub(crate) orientation: MapOrientation,
    pub(crate) heading_smoothed_deg: f32,
    pub(crate) guidance_state: MapGuidanceUiState,
    pub(crate) maneuver: HudManeuver,
    pub(crate) distance_to_maneuver_m: u32,
    pub(crate) remaining_distance_m: u32,
    pub(crate) eta_seconds: u32,
    pub(crate) road_name: StackStr<48>,
    pub(crate) destination_name: StackStr<48>,
}

impl Default for MapEngineState {
    fn default() -> Self {
        Self {
            pack_loaded: false,
            pack_region: StackStr::new(),
            pack_center_lat: 0.0,
            pack_center_lon: 0.0,
            gps_valid: false,
            vehicle_lat: 0.0,
            vehicle_lon: 0.0,
            vehicle_heading_deg: 0.0,
            vehicle_speed_mps: 0.0,
            pan_lat: 0.0,
            pan_lon: 0.0,
            panned: false,
            dragging: false,
            pan_vx_px: 0.0,
            pan_vy_px: 0.0,
            orientation: MapOrientation::HeadingUp,
            heading_smoothed_deg: 0.0,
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
