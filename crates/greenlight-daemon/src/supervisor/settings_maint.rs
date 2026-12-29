// SPDX-License-Identifier: GPL-3.0-or-later
//! Canonical Guest settings hydration & dispatch, volume HAL translation, maintenance cluster
//! sync/ACK rollback, and boot/reboot ACK user notices.

use super::bt_pairing::{cached_paired_devices_to_macs, cached_paired_devices_to_ui};
use super::vehicle_echo::{PendingHalAckTracker, send_hal_cmd_tracked};
use crate::guest_storage::{GuestSettings, GuestStorage};
use crate::mzd_adapter::{MzdGuestClient, kodo_stream_to_mzd_with_latch, kodo_vol_to_mzd};
use crate::pairing::TimezoneChoice;
use crate::subsystems::GuestSubsystems;
use greenlight_carplay::NightModeOverride;
use greenlight_kodo::state::{
    AudioStream as KodoAudioStream, CARPLAY_ROW_COMMANDER_HOME, CAT_CARPLAY, CAT_DISPLAY,
    DISPLAY_ROW_AUDIO_BREATH, DISPLAY_ROW_AUTO_SCREEN_OFF, DISPLAY_ROW_ILLUMINATION,
    DISPLAY_ROW_NIGHT_TRIM, DISPLAY_ROW_TIME_FORMAT, DISPLAY_ROW_TIMEZONE,
    DISPLAY_ROW_WAKE_FOR_NAV, KodoEngine, KodoInput, MaintenanceClusterSyncPlan, RECENT_DRIVES_MAX,
    RecentDriveEntry, SettingRowId,
};
use mzd_protocol::{
    AckStatus, AudioStream as MzdAudioStream, HalCommand, IgnitionState,
    MAINT_ACTION_RESET_OIL_CHANGE, MAINT_ACTION_RESET_OIL_DETERIORATION,
    MAINT_ACTION_RESET_SCHEDULED_MAINT, MAINT_ACTION_RESET_TIRE_ROTATION,
    MAINT_ACTION_SET_OIL_MONITOR_MODE, MaintenanceAction, NightModePolicy, VehicleGear,
};
use std::collections::HashMap;

pub(super) fn enter_boot_menu_ack_error_notice(status: AckStatus, detail: &str) -> Option<&str> {
    if status == AckStatus::Ok {
        return None;
    }
    if status == AckStatus::BlockedByInterlock {
        return Some("Shift to Park for Boot Options");
    }
    let trimmed = detail.trim();
    if !trimmed.is_empty() {
        Some(trimmed)
    } else {
        Some("Boot Options unavailable")
    }
}

pub(super) fn reboot_stock_ack_error_notice(
    status: AckStatus,
    detail: &str,
    live_usb_try: bool,
) -> Option<&str> {
    if status == AckStatus::Ok {
        return None;
    }
    if status == AckStatus::BlockedByInterlock {
        return Some(if live_usb_try {
            "Shift to Park to return to Mazda Connect"
        } else {
            "Shift to Park to Reboot"
        });
    }
    let trimmed = detail.trim();
    if !trimmed.is_empty() {
        Some(trimmed)
    } else if live_usb_try {
        Some("Return to Mazda Connect unavailable")
    } else {
        Some("Reboot to Stock unavailable")
    }
}

/// Translate `KodoAction::SetVolume` into `mzd-protocol` commands.
///
/// Only `AudioStream::Music` emits `HalCommand::SetMute` — adjusting Nav, Voice, or Phone prompt
/// volume MUST NEVER send `SetMute { muted: false }` and accidentally unmute muted Music!
pub(super) fn volume_action_to_hal_cmds(
    stream: KodoAudioStream,
    level: u8,
    muted: bool,
    max_vol: u8,
    last_latched_mzd: Option<MzdAudioStream>,
) -> (HalCommand, Option<HalCommand>) {
    let vol_cmd = HalCommand::SetVolume {
        level: kodo_vol_to_mzd(level, max_vol),
        stream: Some(kodo_stream_to_mzd_with_latch(stream, last_latched_mzd)),
    };
    let mute_cmd =
        matches!(stream, KodoAudioStream::Music).then_some(HalCommand::SetMute { muted });
    (vol_cmd, mute_cmd)
}

/// Silently hydrate all persisted Display & CarPlay settings into `KodoEngine` and `GuestSubsystems`
/// using canonical `(CAT_*, *_ROW_*)` coordinates (invariant across 4-tab and 5-tab layouts).
pub(super) fn hydrate_kodo_and_subsys_from_settings(
    settings: &GuestSettings,
    engine: &mut KodoEngine,
    subsys: &mut GuestSubsystems,
) {
    engine.set_setting_cycle_silent(
        CAT_DISPLAY,
        DISPLAY_ROW_ILLUMINATION,
        settings.illumination_cycle_idx(),
    );
    engine.set_setting_slider_silent(
        CAT_DISPLAY,
        DISPLAY_ROW_NIGHT_TRIM,
        i32::from(settings.night_trim_step),
    );
    engine.set_setting_cycle_silent(
        CAT_DISPLAY,
        DISPLAY_ROW_AUTO_SCREEN_OFF,
        settings.screen_off_cycle_idx(),
    );
    engine.set_setting_toggle_silent(CAT_DISPLAY, DISPLAY_ROW_WAKE_FOR_NAV, settings.wake_for_nav);
    engine.set_setting_toggle_silent(CAT_DISPLAY, DISPLAY_ROW_AUDIO_BREATH, settings.audio_breath);
    engine.set_setting_cycle_silent(
        CAT_DISPLAY,
        DISPLAY_ROW_TIME_FORMAT,
        usize::from(settings.time_format_24h),
    );
    engine.set_setting_cycle_silent(
        CAT_DISPLAY,
        DISPLAY_ROW_TIMEZONE,
        TimezoneChoice::from_iana(&settings.timezone) as usize,
    );
    engine.set_setting_cycle_silent(
        CAT_CARPLAY,
        CARPLAY_ROW_COMMANDER_HOME,
        settings.commander_home_cycle_idx(),
    );

    subsys.set_night_override(settings.night_override());

    let env_home_override = std::env::var("GREENLIGHT_HOME_MODE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .is_some();
    if !env_home_override {
        let (home, fav) = settings.commander_mappings();
        let mut cfg = subsys.buttons.config();
        cfg.home_mapping = home;
        cfg.favorites_mapping = fav;
        subsys.buttons.set_config(cfg);
    }

    if engine.paired_devices().is_empty() && !settings.cached_paired_devices.is_empty() {
        let ui_devs = cached_paired_devices_to_ui(&settings.cached_paired_devices);
        let ui_macs = cached_paired_devices_to_macs(&settings.cached_paired_devices);
        engine.set_paired_devices_with_macs(&ui_devs, &ui_macs);
        if let Some(primary) = settings.cached_paired_devices.first() {
            engine.set_preferred_primary_device(Some(&primary.address), Some(&primary.name));
        }
    }

    if !settings.recent_drives.is_empty() {
        let mut entries = [RecentDriveEntry::default(); RECENT_DRIVES_MAX];
        let mut len = 0usize;
        for d in settings.recent_drives.iter().take(RECENT_DRIVES_MAX) {
            entries[len] = d.to_kodo();
            len += 1;
        }
        engine.handle_input(KodoInput::RecentDrivesLoaded { entries, len }, 0.0);
    }
    engine.handle_input(
        KodoInput::MaintenanceSchedulesLoaded(settings.maintenance_schedules.to_kodo()),
        0.0,
    );
}

#[derive(Debug, Default)]
pub(super) struct MaintSyncState {
    pub(super) pending_cmds: HashMap<u32, (MaintenanceAction, bool)>,
    pub(super) last_synced_plan: Option<MaintenanceClusterSyncPlan>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct VehicleMotionGate {
    pub(super) rev_hw: bool,
    pub(super) ignition: IgnitionState,
    pub(super) speed_kph_x10: u16,
    pub(super) gear: VehicleGear,
}

/// Push debounced, opt-in, edge-triggered Stock Mazda cluster maintenance sync frames
/// (`0x0145`/`0x0131`) strictly when parked + IG-ON + non-Reverse, tracking command IDs silently
/// (`is_user = false`).
///
/// - Never pushes ANY cluster sync frames when no fixed schedule is enabled and nothing was
///   previously synced in this session (100% opt-in safety on fresh installs / Flexible-only cars).
/// - Emits `0x0131` wrench clears (`DD 52/53/54 = 0`) strictly on `Overdue -> Ok` edges, never on
///   boot or routine odometer ticks.
pub(super) fn maybe_sync_maint_cluster_plan(
    mzd: &mut MzdGuestClient,
    hal_ack_tracker: &mut PendingHalAckTracker,
    engine: &KodoEngine,
    motion: VehicleMotionGate,
    maint_sync: &mut MaintSyncState,
) {
    let parked_ig_on = !motion.rev_hw
        && motion.ignition == IgnitionState::Run
        && motion.speed_kph_x10 == 0
        && !matches!(
            motion.gear,
            VehicleGear::Drive | VehicleGear::Low | VehicleGear::Reverse
        );
    if !parked_ig_on || !mzd.is_connected() {
        return;
    }
    // Hold cluster schedule sync while an Oil Monitor Mode switch (`Flexible <-> Fixed`) is
    // awaiting ECU ACK so an optimistic UI flip never races ahead of the ACK with `0x0145` TX.
    if maint_sync
        .pending_cmds
        .values()
        .any(|(act, _)| act.action == MAINT_ACTION_SET_OIL_MONITOR_MODE)
    {
        return;
    }
    let tel = engine.vehicle_telemetry();
    let has_fixed = tel.maint_schedules.has_any_fixed_schedule_enabled();
    if !has_fixed && maint_sync.last_synced_plan.is_none() {
        return;
    }
    let plan = tel.maint_schedules.compute_cluster_sync_plan(
        tel.powertrain.odometer_km,
        tel.utc_day,
        &tel.maint,
    );
    if maint_sync.last_synced_plan == Some(plan) {
        return;
    }
    let (actions, count) = plan.delta_actions(maint_sync.last_synced_plan);
    if count == 0 {
        return;
    }
    let mut all_sent = true;
    for action in actions.into_iter().take(count).flatten() {
        if let Some(id) =
            send_hal_cmd_tracked(mzd, hal_ack_tracker, HalCommand::MaintenanceAction(action))
        {
            if maint_sync.pending_cmds.len() >= 32 {
                maint_sync.pending_cmds.clear();
            }
            maint_sync.pending_cmds.insert(id, (action, false));
        } else {
            all_sent = false;
            break;
        }
    }
    if all_sent {
        maint_sync.last_synced_plan = if has_fixed { Some(plan) } else { None };
        gl_log!(
            "MZD_MAINT_CLUSTER_SYNC: sent={} dist_km={} period={} due=[sched={},tire={},oil={}]",
            count,
            plan.sched_dist_km,
            plan.sched_period_u8,
            plan.sched_due,
            plan.tire_due,
            plan.oil_due
        );
    }
}

/// Concise driver-facing notice for a rejected user-initiated Maintenance HAL command.
pub(super) fn maint_action_ack_error_notice(action: u8, status: AckStatus, detail: &str) -> &str {
    if status == AckStatus::BlockedByInterlock {
        if action == MAINT_ACTION_SET_OIL_MONITOR_MODE {
            "Shift to Park (IG-ON) to change oil mode"
        } else {
            "Shift to Park (IG-ON) to reset"
        }
    } else if !detail.is_empty() {
        detail
    } else if action == MAINT_ACTION_SET_OIL_MONITOR_MODE {
        "Oil mode change unavailable"
    } else {
        "Vehicle action unavailable"
    }
}

/// Reconcile a user-initiated Maintenance HAL ACK against `KodoEngine` and `GuestStorage`.
/// Returns `true` when cluster maintenance sync should be refreshed.
pub(super) fn apply_user_maint_action_ack(
    act: MaintenanceAction,
    ack: &mzd_protocol::HalAck,
    rev_hw: bool,
    elapsed_s: f64,
    engine: &mut KodoEngine,
    storage: &mut GuestStorage,
) -> bool {
    if act.action == MAINT_ACTION_SET_OIL_MONITOR_MODE {
        if ack.status == AckStatus::Ok {
            let tel = engine.vehicle_telemetry_mut();
            let odo = tel.powertrain.odometer_km;
            let day = tel.utc_day;
            let _ = tel.maint_schedules.auto_seed_baselines(odo, day);
            let _ = storage.set_maintenance_schedules(tel.maint_schedules);
        } else {
            let prev_flexible = act.value_u8 != 2;
            engine.handle_input(KodoInput::OilMonitorModeReverted(prev_flexible), elapsed_s);
            let _ = storage.set_maintenance_schedules(engine.vehicle_telemetry().maint_schedules);
            if !rev_hw {
                engine.set_status_notice_for(
                    maint_action_ack_error_notice(act.action, ack.status, &ack.detail),
                    3.0,
                );
            }
        }
        return true;
    }

    if ack.status == AckStatus::Ok
        && matches!(
            act.action,
            MAINT_ACTION_RESET_OIL_DETERIORATION
                | MAINT_ACTION_RESET_OIL_CHANGE
                | MAINT_ACTION_RESET_TIRE_ROTATION
                | MAINT_ACTION_RESET_SCHEDULED_MAINT
        )
    {
        engine.handle_input(KodoInput::MaintenanceResetConfirmed, elapsed_s);
    } else if ack.status != AckStatus::Ok && !rev_hw {
        engine.set_status_notice_for(
            maint_action_ack_error_notice(act.action, ack.status, &ack.detail),
            3.0,
        );
    }
    false
}

/// Push persisted Guest display preferences to `mzdd` (called on boot and on `mzdd` reconnect).
pub(super) fn push_display_prefs_to_mzdd(
    settings: &GuestSettings,
    mzd: &mut MzdGuestClient,
    hal_ack_tracker: &mut PendingHalAckTracker,
) {
    let _ = send_hal_cmd_tracked(
        mzd,
        hal_ack_tracker,
        HalCommand::SetNightMode {
            mode: settings.night_mode_policy(),
        },
    );
    let _ = send_hal_cmd_tracked(
        mzd,
        hal_ack_tracker,
        HalCommand::SetNightTrimStep {
            step: settings.night_trim_step.clamp(-5, 5),
        },
    );
    let _ = send_hal_cmd_tracked(
        mzd,
        hal_ack_tracker,
        HalCommand::SetScreenOffTimeout {
            seconds: settings.screen_off_timeout_secs,
            wake_for_nav: Some(settings.wake_for_nav),
        },
    );
}

/// Apply one canonical `KodoAction::SettingChanged` onto `GuestStorage` + `GuestSubsystems`.
///
/// Returns `(optional HalCommand to dispatch to mzdd, force_clock_refresh)`.
pub(super) fn apply_canonical_setting_change(
    cat_idx: usize,
    row_idx: usize,
    value: i32,
    storage: &mut GuestStorage,
    subsys: &mut GuestSubsystems,
) -> (Option<HalCommand>, bool) {
    match SettingRowId::from_canonical(cat_idx, row_idx) {
        Some(SettingRowId::DisplayIllumination) => {
            let (ov, policy) = match value {
                1 => (NightModeOverride::ForceNight, NightModePolicy::Night),
                2 => (NightModeOverride::ForceDay, NightModePolicy::Day),
                _ => (NightModeOverride::AutoCarSync, NightModePolicy::Auto),
            };
            storage.settings_mut().set_night_override(ov);
            subsys.set_night_override(ov);
            (Some(HalCommand::SetNightMode { mode: policy }), false)
        }
        Some(SettingRowId::DisplayAutoScreenOff) => {
            let secs = GuestSettings::screen_off_secs_from_cycle(value.max(0) as usize);
            storage.settings_mut().screen_off_timeout_secs = secs;
            let wake = storage.settings().wake_for_nav;
            (
                Some(HalCommand::SetScreenOffTimeout {
                    seconds: secs,
                    wake_for_nav: Some(wake),
                }),
                false,
            )
        }
        Some(SettingRowId::DisplayWakeForNav) => {
            let wake = value != 0;
            storage.settings_mut().wake_for_nav = wake;
            let secs = storage.settings().screen_off_timeout_secs;
            (
                Some(HalCommand::SetScreenOffTimeout {
                    seconds: secs,
                    wake_for_nav: Some(wake),
                }),
                false,
            )
        }
        Some(SettingRowId::DisplayAudioBreath) => {
            storage.settings_mut().audio_breath = value != 0;
            (None, false)
        }
        Some(SettingRowId::DisplayTimeFormat) => {
            storage.settings_mut().time_format_24h = value != 0;
            (None, true)
        }
        Some(SettingRowId::DisplayTimezone) => {
            storage.settings_mut().timezone = TimezoneChoice::from_index(value).to_iana().into();
            (None, true)
        }
        Some(SettingRowId::CarPlayCommanderHome) => {
            let (home, fav) = GuestSettings::commander_home_from_cycle(value.max(0) as usize);
            storage.settings_mut().set_commander_mapping(home, fav);
            let mut cfg = subsys.buttons.config();
            cfg.home_mapping = home;
            cfg.favorites_mapping = fav;
            subsys.buttons.set_config(cfg);
            (None, false)
        }
        _ => (None, false),
    }
}
