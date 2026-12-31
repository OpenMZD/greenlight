// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for canonical settings dispatch, volume/L1 input gating, vehicle echo guard,
//! maintenance actions, and HAL ACK tracking.

use super::tmp_storage;
use crate::guest_storage::GuestStorage;
use crate::mzd_adapter::hal_command_label;
use crate::subsystems::GuestSubsystems;
use crate::supervisor::display_backend::guest_ready_caps_for_display;
use crate::supervisor::hal_dispatch::{HalTunerUpdate, apply_hal_tuner_event};
use crate::supervisor::input_dispatch::should_skip_l1_input;
use crate::supervisor::settings_maint::{
    MaintSyncState, VehicleMotionGate, apply_canonical_setting_change, apply_user_maint_action_ack,
    enter_boot_menu_ack_error_notice, hydrate_kodo_and_subsys_from_settings,
    maint_action_ack_error_notice, maybe_sync_maint_cluster_plan, reboot_stock_ack_error_notice,
    volume_action_to_hal_cmds,
};
use crate::supervisor::vehicle_echo::{
    MAX_PENDING_HAL_ACKS, PendingHalAckTracker, VEHICLE_ECHO_GRACE, VehicleStateEchoGuard,
    vehicle_setting_ack_error_notice,
};
use greenlight_carplay::{ButtonRouterConfig, CommanderHomeMapping, FavoritesMapping};
use greenlight_kodo::state::{
    AudioStream as KodoAudioStream, CARPLAY_ROW_COMMANDER_HOME, CAT_CARPLAY, CAT_DISPLAY,
    DISPLAY_ROW_AUDIO_BREATH, DISPLAY_ROW_AUTO_SCREEN_OFF, DISPLAY_ROW_ILLUMINATION,
    DISPLAY_ROW_TIMEZONE, DISPLAY_ROW_WAKE_FOR_NAV, KodoEngine, KodoVehicleState,
    vehicle_setting_key_slot,
};
use mzd_protocol::{
    AckStatus, AudioEqParam, AudioStream as MzdAudioStream, GUEST_CAP_BOOT_UI,
    GUEST_CAP_BT_PAIRING_EVENTS, GUEST_CAP_CAMERA_MODE, GUEST_CAP_EXTENDED_TELEMETRY,
    GUEST_CAP_REVERSE_RENDER, HalAck, HalCommand, INPUT_FLAG_STEALTH_DARK,
    INPUT_FLAG_WAKE_CONSUMED, MAINT_ACTION_RESET_OIL_CHANGE, MaintenanceAction, NightModePolicy,
    RadioBand, VehicleSettingKey as MzdVehicleSettingKey, VehicleSettingValue,
};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[test]
fn p1_1_volume_set_only_mutes_music_and_l1_consumed_inputs_are_skipped() {
    let (v_nav, m_nav) = volume_action_to_hal_cmds(KodoAudioStream::Nav, 50, false, 63, None);
    assert!(matches!(
        v_nav,
        HalCommand::SetVolume {
            stream: Some(MzdAudioStream::Nav),
            ..
        }
    ));
    assert!(m_nav.is_none(), "Nav volume must never emit SetMute");

    let (v_phone, m_phone) = volume_action_to_hal_cmds(KodoAudioStream::Phone, 40, false, 63, None);
    assert!(matches!(
        v_phone,
        HalCommand::SetVolume {
            stream: Some(MzdAudioStream::Call),
            ..
        }
    ));
    assert!(m_phone.is_none(), "Phone volume must never emit SetMute");

    let (v_voice, m_voice) = volume_action_to_hal_cmds(
        KodoAudioStream::Phone,
        40,
        false,
        63,
        Some(MzdAudioStream::Voice),
    );
    assert!(matches!(
        v_voice,
        HalCommand::SetVolume {
            stream: Some(MzdAudioStream::Voice),
            ..
        }
    ));
    assert!(m_voice.is_none(), "Voice volume must never emit SetMute");

    let (_, m_music) = volume_action_to_hal_cmds(KodoAudioStream::Music, 40, true, 63, None);
    assert_eq!(m_music, Some(HalCommand::SetMute { muted: true }));

    assert!(should_skip_l1_input(INPUT_FLAG_WAKE_CONSUMED));
    assert!(should_skip_l1_input(INPUT_FLAG_STEALTH_DARK));
    assert!(!should_skip_l1_input(0));
}

#[test]
fn p1_2_canonical_settings_dispatch_persist_and_never_clobber_auto_illumination() {
    let mut storage = tmp_storage("p12");
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut engine = KodoEngine::new_live();

    let (cmd_n, _) = apply_canonical_setting_change(
        CAT_DISPLAY,
        DISPLAY_ROW_ILLUMINATION,
        1,
        &mut storage,
        &mut subsys,
    );
    assert_eq!(
        cmd_n,
        Some(HalCommand::SetNightMode {
            mode: NightModePolicy::Night
        })
    );
    assert_eq!(storage.settings().night_mode, "night");

    let (cmd_a, _) = apply_canonical_setting_change(
        CAT_DISPLAY,
        DISPLAY_ROW_ILLUMINATION,
        0,
        &mut storage,
        &mut subsys,
    );
    assert_eq!(
        cmd_a,
        Some(HalCommand::SetNightMode {
            mode: NightModePolicy::Auto
        })
    );
    assert_eq!(storage.settings().night_mode, "auto");

    let (cmd_so, _) = apply_canonical_setting_change(
        CAT_DISPLAY,
        DISPLAY_ROW_AUTO_SCREEN_OFF,
        3,
        &mut storage,
        &mut subsys,
    );
    assert_eq!(
        cmd_so,
        Some(HalCommand::SetScreenOffTimeout {
            seconds: 60,
            wake_for_nav: Some(true),
        })
    );
    assert_eq!(storage.settings().screen_off_timeout_secs, 60);

    let (cmd_wn, _) = apply_canonical_setting_change(
        CAT_DISPLAY,
        DISPLAY_ROW_WAKE_FOR_NAV,
        0,
        &mut storage,
        &mut subsys,
    );
    assert_eq!(
        cmd_wn,
        Some(HalCommand::SetScreenOffTimeout {
            seconds: 60,
            wake_for_nav: Some(false),
        })
    );
    assert!(!storage.settings().wake_for_nav);

    let (cmd_ab, _) = apply_canonical_setting_change(
        CAT_DISPLAY,
        DISPLAY_ROW_AUDIO_BREATH,
        0,
        &mut storage,
        &mut subsys,
    );
    assert!(cmd_ab.is_none());
    assert!(!storage.settings().audio_breath);

    let (cmd_tz, force_clk) = apply_canonical_setting_change(
        CAT_DISPLAY,
        DISPLAY_ROW_TIMEZONE,
        3,
        &mut storage,
        &mut subsys,
    );
    assert!(cmd_tz.is_none());
    assert!(force_clk);
    assert_eq!(storage.settings().timezone, "America/Los_Angeles");

    let (cmd_ch, _) = apply_canonical_setting_change(
        CAT_CARPLAY,
        CARPLAY_ROW_COMMANDER_HOME,
        2,
        &mut storage,
        &mut subsys,
    );
    assert!(cmd_ch.is_none());
    assert_eq!(
        subsys.buttons.config().home_mapping,
        CommanderHomeMapping::ShortExitsToGreenlight
    );
    assert_eq!(
        subsys.buttons.config().favorites_mapping,
        FavoritesMapping::NativeFavorites
    );
    assert_eq!(storage.settings().commander_home, "short");

    let mut fresh_subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    hydrate_kodo_and_subsys_from_settings(storage.settings(), &mut engine, &mut fresh_subsys);
    assert_eq!(
        fresh_subsys.buttons.config().home_mapping,
        CommanderHomeMapping::ShortExitsToGreenlight
    );

    let _ = std::fs::remove_dir_all(storage.dir());
}

#[test]
fn reboot_stock_ack_error_notice_maps_ok_interlock_detail_and_try_mode() {
    assert_eq!(
        reboot_stock_ack_error_notice(AckStatus::Ok, "", false),
        None
    );
    assert_eq!(
        reboot_stock_ack_error_notice(AckStatus::Ok, "rebooting", true),
        None
    );
    assert_eq!(
        reboot_stock_ack_error_notice(AckStatus::BlockedByInterlock, "", false),
        Some("Shift to Park to Reboot")
    );
    assert_eq!(
        reboot_stock_ack_error_notice(AckStatus::BlockedByInterlock, "", true),
        Some("Shift to Park to return to Mazda Connect")
    );
    assert_eq!(
        reboot_stock_ack_error_notice(AckStatus::BadRequest, "kexec helper missing", true),
        Some("kexec helper missing")
    );
    assert_eq!(
        reboot_stock_ack_error_notice(AckStatus::Unsupported, "   ", false),
        Some("Reboot to Stock unavailable")
    );
    assert_eq!(
        reboot_stock_ack_error_notice(AckStatus::Unsupported, "", true),
        Some("Return to Mazda Connect unavailable")
    );
}

#[test]
fn enter_boot_menu_ack_error_notice_maps_ok_interlock_and_detail() {
    assert_eq!(enter_boot_menu_ack_error_notice(AckStatus::Ok, ""), None);
    assert_eq!(
        enter_boot_menu_ack_error_notice(AckStatus::Ok, "entering boot menu"),
        None
    );
    assert_eq!(
        enter_boot_menu_ack_error_notice(AckStatus::BlockedByInterlock, ""),
        Some("Shift to Park for Boot Options")
    );
    assert_eq!(
        enter_boot_menu_ack_error_notice(AckStatus::BadRequest, "mzd-boot missing"),
        Some("mzd-boot missing")
    );
    assert_eq!(
        enter_boot_menu_ack_error_notice(AckStatus::Unsupported, "   "),
        Some("Boot Options unavailable")
    );
}

#[test]
fn wave27_vehicle_echo_guard_eq_suppresses_stale_confirms_and_expires() {
    let mut guard = VehicleStateEchoGuard::default();
    let mut veh = KodoVehicleState::default();
    let t0 = Instant::now();

    guard.on_local_eq(&mut veh, AudioEqParam::Bass, 1, t0);
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 1);
    assert!(
        !guard.apply_hal_audio(
            &mut veh,
            false,
            [(AudioEqParam::Bass, 0)],
            t0 + Duration::from_millis(20),
        ),
        "stale pre-TX Bass=0 echo must be suppressed"
    );
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 1);

    guard.on_local_eq(
        &mut veh,
        AudioEqParam::Bass,
        2,
        t0 + Duration::from_millis(40),
    );
    guard.on_local_eq(
        &mut veh,
        AudioEqParam::Bass,
        3,
        t0 + Duration::from_millis(80),
    );
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 3);

    assert!(!guard.apply_hal_audio(
        &mut veh,
        false,
        [(AudioEqParam::Bass, 1)],
        t0 + Duration::from_millis(160),
    ));
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 3);

    assert!(guard.apply_hal_audio(
        &mut veh,
        true,
        [(AudioEqParam::Bass, 0), (AudioEqParam::Treble, 2)],
        t0 + Duration::from_millis(200),
    ));
    assert!(veh.bose_amp_present);
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 3);
    assert_eq!(veh.eq_value(AudioEqParam::Treble), 2);

    assert!(!guard.apply_hal_audio(
        &mut veh,
        true,
        [(AudioEqParam::Bass, 3)],
        t0 + Duration::from_millis(220),
    ));
    assert!(guard.apply_hal_audio(
        &mut veh,
        true,
        [(AudioEqParam::Bass, 2)],
        t0 + Duration::from_millis(250),
    ));
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 2);

    let t_edit = t0 + Duration::from_millis(300);
    guard.on_local_eq(&mut veh, AudioEqParam::Bass, 5, t_edit);
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 5);
    assert!(!guard.apply_hal_audio(
        &mut veh,
        true,
        [(AudioEqParam::Bass, 4)],
        t_edit + Duration::from_millis(599),
    ));
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 5);
    assert!(guard.apply_hal_audio(
        &mut veh,
        true,
        [(AudioEqParam::Bass, 4)],
        t_edit + VEHICLE_ECHO_GRACE,
    ));
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 4);

    let t_reconn = t_edit + Duration::from_secs(1);
    guard.on_local_eq(&mut veh, AudioEqParam::Bass, 6, t_reconn);
    guard.clear_pending();
    assert!(guard.apply_hal_audio(
        &mut veh,
        true,
        [(AudioEqParam::Bass, 1)],
        t_reconn + Duration::from_millis(10),
    ));
    assert_eq!(veh.eq_value(AudioEqParam::Bass), 1);
}

#[test]
fn wave27_vehicle_echo_guard_bcm_and_hud_brightness() {
    let mut guard = VehicleStateEchoGuard::default();
    let mut veh = KodoVehicleState::default();
    let t0 = Instant::now();

    guard.on_local_bcm(
        &mut veh,
        MzdVehicleSettingKey::WalkAwayLock,
        VehicleSettingValue::Bool(true),
        t0,
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::WalkAwayLock), 1);
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::WalkAwayLock,
        &VehicleSettingValue::Bool(false),
        t0 + Duration::from_millis(100),
    ));
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::WalkAwayLock), 1);
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::WalkAwayLock,
        &VehicleSettingValue::Bool(true),
        t0 + Duration::from_millis(140),
    ));
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::WalkAwayLock,
        &VehicleSettingValue::Bool(false),
        t0 + Duration::from_millis(160),
    ));
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::WalkAwayLock), 0);

    guard.on_local_bcm(
        &mut veh,
        MzdVehicleSettingKey::HudHeight,
        VehicleSettingValue::Int(7),
        t0 + Duration::from_millis(200),
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudHeight), 7);
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudHeight,
        &VehicleSettingValue::Int(4),
        t0 + Duration::from_millis(799),
    ));
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudHeight,
        &VehicleSettingValue::Int(4),
        t0 + Duration::from_millis(800),
    ));
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudHeight), 4);

    let t_hud = t0 + Duration::from_secs(2);
    guard.on_local_hud_brightness(&mut veh, 80, t_hud);
    guard.on_local_hud_brightness(&mut veh, 90, t_hud + Duration::from_millis(30));
    assert_eq!(veh.hud_brightness_percent, 90);
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(60),
        t_hud + Duration::from_millis(80),
    ));
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(80),
        t_hud + Duration::from_millis(120),
    ));
    assert_eq!(veh.hud_brightness_percent, 90);
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(90),
        t_hud + Duration::from_millis(150),
    ));
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(75),
        t_hud + Duration::from_millis(180),
    ));
    assert_eq!(veh.hud_brightness_percent, 75);

    guard.on_local_hud_brightness(&mut veh, 100, t_hud + Duration::from_millis(200));
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(70),
        t_hud + Duration::from_millis(799),
    ));
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(70),
        t_hud + Duration::from_millis(800),
    ));
    assert_eq!(veh.hud_brightness_percent, 70);

    let t_neg = t0 + Duration::from_secs(4);
    guard.on_local_bcm(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        VehicleSettingValue::Int(-5),
        t_neg,
    );
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(0),
        t_neg + Duration::from_millis(50),
    ));
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudBrightness), -5);
    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(-5),
        t_neg + Duration::from_millis(100),
    ));
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudBrightness), -5);
}

#[test]
fn wave29_extended_telemetry_caps_and_signed_hud_brightness_step_echoes() {
    assert_eq!(
        guest_ready_caps_for_display(true),
        GUEST_CAP_REVERSE_RENDER
            | GUEST_CAP_BOOT_UI
            | GUEST_CAP_EXTENDED_TELEMETRY
            | GUEST_CAP_BT_PAIRING_EVENTS
            | mzd_protocol::GUEST_CAP_TUNER_STATE
            | GUEST_CAP_CAMERA_MODE
    );
    assert_eq!(guest_ready_caps_for_display(false), 0);

    let mut veh = KodoVehicleState::default();
    let hud_slot = vehicle_setting_key_slot(MzdVehicleSettingKey::HudBrightness).unwrap();
    veh.bcm_verified[hud_slot] = true;
    veh.hud_brightness_percent = 50;

    let mut guard = VehicleStateEchoGuard::default();
    let t0 = Instant::now();

    guard.on_local_hud_brightness(&mut veh, 90, t0);
    assert_eq!(veh.hud_brightness_percent, 90);
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudBrightness), 16);

    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(10),
        t0 + Duration::from_millis(80),
    ));
    assert_eq!(veh.hud_brightness_percent, 90);
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudBrightness), 16);

    assert!(!guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(16),
        t0 + Duration::from_millis(120),
    ));
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        &VehicleSettingValue::Int(-20),
        t0 + Duration::from_millis(160),
    ));
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudBrightness), -20);
    assert_eq!(veh.hud_brightness_percent, 0);

    guard.on_local_bcm(
        &mut veh,
        MzdVehicleSettingKey::HudBrightness,
        VehicleSettingValue::Int(-12),
        t0 + Duration::from_secs(1),
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::HudBrightness), -12);
    assert_eq!(veh.hud_brightness_percent, 20);
}

#[test]
fn wave29_bcm_ack_rollback_and_door_lock_mode_at5_tightening() {
    let mut veh = KodoVehicleState::default();
    let dlm_slot = vehicle_setting_key_slot(MzdVehicleSettingKey::DoorLockMode).unwrap();
    let wal_slot = vehicle_setting_key_slot(MzdVehicleSettingKey::WalkAwayLock).unwrap();
    veh.bcm_verified[dlm_slot] = true;
    veh.bcm_verified[wal_slot] = true;
    veh.set_bcm_value(
        MzdVehicleSettingKey::DoorLockMode,
        &VehicleSettingValue::Int(4),
    );
    veh.set_bcm_value(
        MzdVehicleSettingKey::WalkAwayLock,
        &VehicleSettingValue::Bool(true),
    );
    assert_eq!(veh.bcm_max_values[dlm_slot], 5);

    let mut guard = VehicleStateEchoGuard::default();
    let t0 = Instant::now();

    guard.on_local_bcm_tracked(
        &mut veh,
        42,
        MzdVehicleSettingKey::DoorLockMode,
        VehicleSettingValue::Int(5),
        t0,
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::DoorLockMode), 5);
    assert_eq!(
        guard.on_bcm_ack(&mut veh, 42, AckStatus::InvalidValue),
        Some((
            MzdVehicleSettingKey::DoorLockMode,
            AckStatus::InvalidValue,
            true
        ))
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::DoorLockMode), 4);
    assert_eq!(veh.bcm_max_values[dlm_slot], 4);
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        MzdVehicleSettingKey::DoorLockMode,
        &VehicleSettingValue::Int(2),
        t0 + Duration::from_millis(20),
    ));
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::DoorLockMode), 2);

    guard.on_local_bcm_tracked(
        &mut veh,
        43,
        MzdVehicleSettingKey::WalkAwayLock,
        VehicleSettingValue::Bool(false),
        t0 + Duration::from_millis(50),
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::WalkAwayLock), 0);
    assert_eq!(
        guard.on_bcm_ack(&mut veh, 43, AckStatus::BlockedByInterlock),
        Some((
            MzdVehicleSettingKey::WalkAwayLock,
            AckStatus::BlockedByInterlock,
            true
        ))
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::WalkAwayLock), 1);

    guard.on_local_bcm_tracked(
        &mut veh,
        50,
        MzdVehicleSettingKey::DoorLockMode,
        VehicleSettingValue::Int(3),
        t0 + Duration::from_millis(100),
    );
    guard.on_local_bcm_tracked(
        &mut veh,
        51,
        MzdVehicleSettingKey::DoorLockMode,
        VehicleSettingValue::Int(4),
        t0 + Duration::from_millis(110),
    );
    assert_eq!(
        guard.on_bcm_ack(&mut veh, 50, AckStatus::Ok),
        Some((MzdVehicleSettingKey::DoorLockMode, AckStatus::Ok, false))
    );
    assert_eq!(
        guard.on_bcm_ack(&mut veh, 51, AckStatus::InhibitedByReverse),
        Some((
            MzdVehicleSettingKey::DoorLockMode,
            AckStatus::InhibitedByReverse,
            true
        ))
    );
    assert_eq!(veh.bcm_value(MzdVehicleSettingKey::DoorLockMode), 3);

    guard.on_local_bcm_tracked(
        &mut veh,
        60,
        MzdVehicleSettingKey::WalkAwayLock,
        VehicleSettingValue::Bool(false),
        t0 + Duration::from_millis(200),
    );
    guard.clear_pending();
    assert_eq!(
        guard.on_bcm_ack(&mut veh, 60, AckStatus::InvalidValue),
        None
    );
    assert_eq!(
        vehicle_setting_ack_error_notice(AckStatus::BlockedByInterlock, "ignition required"),
        "Ignition required"
    );
    assert_eq!(
        vehicle_setting_ack_error_notice(AckStatus::BlockedByInterlock, "not parked"),
        "Shift to Park to change"
    );
    assert_eq!(
        vehicle_setting_ack_error_notice(AckStatus::InvalidValue, ""),
        "Option not supported on this trim"
    );
}

#[test]
fn wave30_oil_mode_ack_commit_rollback_and_notice_text() {
    let dir = PathBuf::from(format!(
        "/tmp/gl-sup-w30-oilmode-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut storage = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    let mut engine = KodoEngine::new_live();
    assert!(engine.vehicle_telemetry().maint_schedules.oil_flexible);
    assert!(storage.settings().maintenance_schedules.oil_flexible);

    engine.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
    let act_to_fixed = MaintenanceAction::set_oil_monitor_fixed();
    let ack_blocked = HalAck {
        status: AckStatus::BlockedByInterlock,
        detail: String::new(),
        persisted: false,
    };
    assert!(apply_user_maint_action_ack(
        act_to_fixed,
        &ack_blocked,
        false,
        1.0,
        &mut engine,
        &mut storage,
    ));
    assert!(engine.vehicle_telemetry().maint_schedules.oil_flexible);
    assert!(storage.settings().maintenance_schedules.oil_flexible);
    assert_eq!(
        engine.frame().status_notice.as_str(),
        "Shift to Park (IG-ON) to change oil mode"
    );

    engine.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
    let _ = storage.set_maintenance_schedules(engine.vehicle_telemetry().maint_schedules);
    assert!(!storage.settings().maintenance_schedules.oil_flexible);
    let ack_disabled = HalAck {
        status: AckStatus::DisabledByPolicy,
        detail: "live TX disabled".into(),
        persisted: false,
    };
    assert!(apply_user_maint_action_ack(
        act_to_fixed,
        &ack_disabled,
        false,
        2.0,
        &mut engine,
        &mut storage,
    ));
    assert!(engine.vehicle_telemetry().maint_schedules.oil_flexible);
    assert!(storage.settings().maintenance_schedules.oil_flexible);
    assert_eq!(engine.frame().status_notice.as_str(), "live TX disabled");

    engine.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
    let ack_ok = HalAck {
        status: AckStatus::Ok,
        detail: String::new(),
        persisted: true,
    };
    assert!(apply_user_maint_action_ack(
        act_to_fixed,
        &ack_ok,
        false,
        3.0,
        &mut engine,
        &mut storage,
    ));
    assert!(!engine.vehicle_telemetry().maint_schedules.oil_flexible);
    assert!(!storage.settings().maintenance_schedules.oil_flexible);

    assert_eq!(
        maint_action_ack_error_notice(
            MAINT_ACTION_RESET_OIL_CHANGE,
            AckStatus::BlockedByInterlock,
            "",
        ),
        "Shift to Park (IG-ON) to reset"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pending_hal_ack_tracker_bounds_lookup_and_clear() {
    let mut tracker = PendingHalAckTracker::default();
    tracker.track(
        10,
        hal_command_label(&HalCommand::SetEq {
            param: AudioEqParam::Bass,
            value: 2,
        }),
    );
    tracker.track(
        11,
        hal_command_label(&HalCommand::SetHudBrightness { percent: 80 }),
    );
    tracker.track(
        12,
        hal_command_label(&HalCommand::SetCameraMode {
            mode: mzd_protocol::CameraMode::Auto,
        }),
    );
    assert_eq!(tracker.take(12), Some("SetCameraMode"));
    assert_eq!(tracker.take(10), Some("SetEq"));
    assert_eq!(tracker.take(10), None);
    assert_eq!(tracker.take(11), Some("SetHudBrightness"));

    for id in 1..=(MAX_PENDING_HAL_ACKS as u32 + 5) {
        tracker.track(id, "TuneRadio");
    }
    assert_eq!(tracker.entries.len(), MAX_PENDING_HAL_ACKS);
    assert_eq!(tracker.take(1), None);
    assert_eq!(
        tracker.take(MAX_PENDING_HAL_ACKS as u32 + 5),
        Some("TuneRadio")
    );

    tracker.clear();
    assert!(tracker.entries.is_empty());
}

#[test]
fn hal_tuner_zero_freq_and_non_fm_never_clamps_dial_or_wipes_rds() {
    use crate::supervisor::fm::{NativeFm, Request};
    use greenlight_carplay::{ContinuityCommand, Entity};
    use mzd_protocol::TunerState;

    let mut engine = KodoEngine::new_live();

    // Seed a valid FM station with RDS metadata.
    apply_hal_tuner_event(
        &mut engine,
        HalTunerUpdate {
            band: RadioBand::Fm,
            freq_khz: 101_500,
            station: Some("WXYZ"),
            radio_text: Some("Evening Jazz"),
            pty: Some("Jazz"),
            stereo: true,
        },
    );
    assert!((engine.frame().audio.tuned_freq - 101.5).abs() < 0.01);
    let rds = engine.live_rds().expect("expected seeded live RDS");
    assert_eq!(rds.ps.as_str(), "WXYZ");
    assert_eq!(rds.rt.as_str(), "Evening Jazz");

    // Idle/unknown tuner sentinel (`freq_khz == 0`) MUST be ignored (never clamp to 87.7 MHz).
    apply_hal_tuner_event(
        &mut engine,
        HalTunerUpdate {
            band: RadioBand::Fm,
            freq_khz: 0,
            station: None,
            radio_text: None,
            pty: None,
            stereo: false,
        },
    );
    assert!((engine.frame().audio.tuned_freq - 101.5).abs() < 0.01);
    let rds_after_zero = engine.live_rds().expect("RDS preserved across freq_khz=0");
    assert_eq!(rds_after_zero.ps.as_str(), "WXYZ");

    // Non-FM band updates MUST also leave FM dial & RDS untouched.
    apply_hal_tuner_event(
        &mut engine,
        HalTunerUpdate {
            band: RadioBand::Am,
            freq_khz: 880,
            station: Some("AM880"),
            radio_text: None,
            pty: None,
            stereo: false,
        },
    );
    assert!((engine.frame().audio.tuned_freq - 101.5).abs() < 0.01);
    assert_eq!(engine.live_rds().unwrap().ps.as_str(), "WXYZ");

    // Valid new FM frequency updates the dial and refreshes RDS cleanly.
    apply_hal_tuner_event(
        &mut engine,
        HalTunerUpdate {
            band: RadioBand::Fm,
            freq_khz: 98_700,
            station: Some("KODO"),
            radio_text: Some("Night Drive"),
            pty: Some("Rock"),
            stereo: true,
        },
    );
    assert!((engine.frame().audio.tuned_freq - 98.7).abs() < 0.01);
    let rds_new = engine.live_rds().expect("expected updated live RDS");
    assert_eq!(rds_new.ps.as_str(), "KODO");
    assert_eq!(rds_new.rt.as_str(), "Night Drive");

    // A matched tuner state (not metadata or a persisted ACK) yields main audio.
    let mut fm = NativeFm::default();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.modes.on_carplay_connected();
    subsys
        .modes
        .sync_main_audio_snapshot(Entity::Controller, Entity::Controller, false);
    let ok = HalAck {
        status: AckStatus::Ok,
        persisted: false,
        detail: String::new(),
    };
    let next_owner = |sys: &mut GuestSubsystems| match sys.outbox_continuity.pop_front() {
        Some(ContinuityCommand::ChangeModes { request }) => request.main_audio.map(|r| r.entity),
        _ => None,
    };
    assert!(!fm.ready());
    fm.on_tuner_state(TunerState::Released, 0, &mut engine);
    assert_eq!(
        fm.update(&mut engine, &mut subsys, None, Some(98_700), 1),
        Some(Request::Tune(98_700))
    );
    fm.dispatched(Some(1), 1, &mut engine);
    fm.on_ack(1, &ok, 2, &mut engine);
    fm.on_tuner_state(TunerState::Tuning, 0, &mut engine);
    assert!(!fm.accepts_metadata(98_700));
    assert!(fm.update(&mut engine, &mut subsys, None, None, 3).is_none());
    assert!(subsys.outbox_continuity.is_empty());
    fm.on_tuner_state(TunerState::Tuned, 98_700, &mut engine);
    assert!(fm.accepts_metadata(98_700));
    assert!(!fm.accepts_metadata(0));
    assert!(fm.update(&mut engine, &mut subsys, None, None, 4).is_none());
    assert_eq!(next_owner(&mut subsys), Some(Entity::Accessory));
    subsys
        .modes
        .sync_main_audio_snapshot(Entity::Accessory, Entity::Accessory, false);

    // Loss under Reverse must never transfer main audio back to the phone on wake.
    subsys.modes.set_reverse_engaged(true);
    fm.on_tuner_state(TunerState::Lost, 0, &mut engine);
    assert!(fm.update(&mut engine, &mut subsys, None, None, 5).is_none());
    subsys.modes.set_reverse_engaged(false);
    assert!(fm.update(&mut engine, &mut subsys, None, None, 6).is_none());
    assert!(subsys.outbox_continuity.is_empty());

    // An explicit return waits for release even across a long call.
    subsys.focus_carplay(None, 7, &mut engine, 0.007);
    subsys.outbox_continuity.clear();
    let request = fm.update(&mut engine, &mut subsys, None, None, 7).unwrap();
    assert_eq!(request.command(), HalCommand::ReleaseTuner);
    fm.dispatched(Some(2), 7, &mut engine);
    fm.on_ack(2, &ok, 8, &mut engine);
    fm.on_tuner_state(TunerState::Releasing, 0, &mut engine);
    subsys.modes.set_phone_call(Some(Entity::Controller));
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 12_000)
            .is_none()
    );
    subsys.modes.set_phone_call(None);
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 12_001)
            .is_none()
    );
    assert!(subsys.outbox_continuity.is_empty());
    fm.on_tuner_state(TunerState::Released, 0, &mut engine);
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 12_002)
            .is_none()
    );
    assert_eq!(next_owner(&mut subsys), Some(Entity::Controller));
}

fn drain_maint_cmds(conn: &mut mzd_protocol::HalConn) -> Vec<MaintenanceAction> {
    use mzd_protocol::HalFrame;
    let mut out = Vec::new();
    while let Ok(Some(frame)) = conn.try_recv() {
        if let HalFrame::Command {
            cmd: HalCommand::MaintenanceAction(act),
            ..
        } = frame
        {
            out.push(act);
        }
    }
    out
}

fn spawn_maint_sync_loopback() -> (
    PathBuf,
    mzd_protocol::StateShmWriter,
    mzd_protocol::InputServer,
    crate::mzd_adapter::MzdGuestClient,
    mzd_protocol::HalConn,
) {
    use crate::mzd_adapter::MzdGuestClient;
    use mzd_protocol::{
        HAL_SOCK_FILE, HalServer, INPUT_SOCK_FILE, InputServer, STATE_SHM_FILE, StateShmWriter,
        StateSnapshot,
    };
    let dir = PathBuf::from(format!(
        "/tmp/gl-sup-maint-sync-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let shm_w =
        StateShmWriter::create(&dir.join(STATE_SHM_FILE), &StateSnapshot::default()).unwrap();
    let inp_srv = InputServer::bind(&dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();
    let mut mzd = MzdGuestClient::new(&dir);
    assert!(mzd.connect_with_wait(Duration::from_secs(1)));
    let dl = Instant::now() + Duration::from_secs(2);
    let srv_conn = loop {
        if let Ok(Some(c)) = hal_srv.accept_nonblocking() {
            break c;
        }
        assert!(Instant::now() < dl, "timed out accepting HalServer conn");
        std::thread::sleep(Duration::from_millis(2));
    };
    (dir, shm_w, inp_srv, mzd, srv_conn)
}

#[test]
fn maint_cluster_sync_is_strictly_opt_in_and_edge_only_for_wrench_clears() {
    use greenlight_kodo::state::{KodoInput, PowertrainTelemetry};
    use mzd_protocol::{
        IgnitionState, MAINT_SCHED_DIST_MAX, MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT,
        MaintenanceEvent, VehicleGear,
    };

    let (dir, _shm_w, _inp_srv, mut mzd, mut srv_conn) = spawn_maint_sync_loopback();
    let mut ack_tracker = PendingHalAckTracker::default();
    let mut maint_sync = MaintSyncState::default();
    let mut engine = KodoEngine::new_live();
    let motion = VehicleMotionGate {
        rev_hw: false,
        ignition: IgnitionState::Run,
        speed_kph_x10: 0,
        gear: VehicleGear::Park,
    };

    // 1. Fresh install + odometer + UTC day + Flexible Oil 70%: ZERO cluster TX on boot/ticks!
    engine.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            odometer_km: Some(98_000),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );
    engine.handle_input(KodoInput::UtcDayUpdated(Some(20_800)), 1.0);
    engine.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_ACTIVE | MAINT_VALID_OIL_DTR_PCT,
            oil_deterioration_active: 1,
            oil_deterioration_pct: 70,
            ..MaintenanceEvent::default()
        }),
        1.1,
    );
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert!(drain_maint_cmds(&mut srv_conn).is_empty());

    // 2. Enable Tire Rotation (3,000 km left) -> ONLY 0x0145 dist sent; ZERO 0x0131 clears!
    {
        let tires = &mut engine.vehicle_telemetry_mut().maint_schedules.tires;
        tires.enabled = true;
        tires.interval_km = 8_000;
        tires.last_reset_odo_km = Some(93_000); // 3,000 km remaining at 98,000 km
    }
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert_eq!(
        drain_maint_cmds(&mut srv_conn),
        vec![MaintenanceAction::set_scheduled_dist(3_000)]
    );

    // Routine odometer tick (+100 km) -> ONLY 0x0145 dist updated; ZERO 0x0131 clears!
    engine.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            odometer_km: Some(98_100),
            ..PowertrainTelemetry::default()
        }),
        2.0,
    );
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert_eq!(
        drain_maint_cmds(&mut srv_conn),
        vec![MaintenanceAction::set_scheduled_dist(2_900)]
    );

    // 3. Overdue -> SetScheduledDist(0) + set_tire_rotation_due(1)
    engine.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            odometer_km: Some(101_000),
            ..PowertrainTelemetry::default()
        }),
        3.0,
    );
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert_eq!(
        drain_maint_cmds(&mut srv_conn),
        vec![
            MaintenanceAction::set_scheduled_dist(0),
            MaintenanceAction::set_tire_rotation_due(),
        ]
    );

    // 4. Overdue -> Ok edge -> SetScheduledDist(1000) + clear_tire_rotation(0)
    engine
        .vehicle_telemetry_mut()
        .maint_schedules
        .tires
        .last_reset_odo_km = Some(94_000); // 1,000 km remaining at 101,000 km
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert_eq!(
        drain_maint_cmds(&mut srv_conn),
        vec![
            MaintenanceAction::set_scheduled_dist(1_000),
            MaintenanceAction::clear_tire_rotation(),
        ]
    );

    // 5. Disabling last fixed schedule sends inactive dist sentinel once, then stays silent!
    engine.vehicle_telemetry_mut().maint_schedules.tires.enabled = false;
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert_eq!(
        drain_maint_cmds(&mut srv_conn),
        vec![MaintenanceAction::set_scheduled_dist(MAINT_SCHED_DIST_MAX)]
    );
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert!(drain_maint_cmds(&mut srv_conn).is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

fn setup_flexible_oil_editor_engine() -> KodoEngine {
    use greenlight_kodo::state::{HardKey, KodoInput, PowertrainTelemetry, Screen};
    use mzd_protocol::{
        IgnitionState, MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT, MaintenanceEvent,
        VehicleGear,
    };

    let mut engine = KodoEngine::new_live();
    engine.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    engine.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            odometer_km: Some(98_000),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );
    engine.handle_input(KodoInput::UtcDayUpdated(Some(20_800)), 1.0);
    engine.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_ACTIVE | MAINT_VALID_OIL_DTR_PCT,
            oil_deterioration_active: 1,
            oil_deterioration_pct: 70,
            ..MaintenanceEvent::default()
        }),
        1.1,
    );
    engine.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.2);
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    engine.handle_input(KodoInput::CommanderRotate(1), 1.2); // Focus Mode row
    let _ = engine.drain_actions();
    engine
}

#[test]
fn cycle_oil_mode_holds_cluster_sync_until_ack_and_never_leaks_baselines_on_reject() {
    use greenlight_kodo::state::{HardKey, KodoAction, KodoInput, MaintenanceServiceId};
    use mzd_protocol::{IgnitionState, VehicleGear};

    let (dir, _shm_w, _inp_srv, mut mzd, mut srv_conn) = spawn_maint_sync_loopback();
    let mut storage = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    let mut ack_tracker = PendingHalAckTracker::default();
    let mut maint_sync = MaintSyncState::default();
    let motion = VehicleMotionGate {
        rev_hw: false,
        ignition: IgnitionState::Run,
        speed_kph_x10: 0,
        gear: VehicleGear::Park,
    };

    let mut engine = setup_flexible_oil_editor_engine();
    let pre_tap = engine.vehicle_telemetry().maint_schedules;
    assert!(pre_tap.oil.enabled && pre_tap.oil_flexible);
    assert_eq!(pre_tap.oil.last_reset_odo_km, None);
    assert_eq!(pre_tap.oil.last_reset_utc_day, None);

    // 1. Trigger CycleOilMode (Flexible -> Fixed): MUST NOT seed baselines before ECU ACK!
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    let act_to_fixed = engine
        .drain_actions()
        .find_map(|a| match a {
            KodoAction::MaintenanceAction(m) => Some(m),
            _ => None,
        })
        .expect("CycleOilMode must emit SetOilMonitorMode(Fixed)");
    assert_eq!(act_to_fixed, MaintenanceAction::set_oil_monitor_fixed());
    assert_eq!(
        engine
            .vehicle_telemetry()
            .maint_schedules
            .oil
            .last_reset_odo_km,
        None
    );
    assert_eq!(
        engine
            .vehicle_telemetry()
            .maint_schedules
            .oil
            .last_reset_utc_day,
        None
    );

    // 2. While SetOilMonitorMode is pending, cluster sync MUST emit 0 HAL commands!
    maint_sync.pending_cmds.insert(7, (act_to_fixed, true));
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    assert!(drain_maint_cmds(&mut srv_conn).is_empty());

    // 3. Rejected ACK reverts maint_schedules bit-for-bit identically (zero baseline leak).
    maint_sync.pending_cmds.remove(&7);
    let ack_rej = HalAck {
        status: AckStatus::BlockedByInterlock,
        detail: String::new(),
        persisted: false,
    };
    assert!(apply_user_maint_action_ack(
        act_to_fixed,
        &ack_rej,
        false,
        1.3,
        &mut engine,
        &mut storage,
    ));
    assert_eq!(engine.vehicle_telemetry().maint_schedules, pre_tap);
    assert_eq!(
        storage
            .settings()
            .maintenance_schedules
            .oil
            .last_reset_odo_km,
        None
    );

    // 4. Retry & AckStatus::Ok -> seeds baselines, persists, and syncs 0x0145 cleanly!
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.4);
    let _ = engine.drain_actions();
    let ack_ok = HalAck {
        status: AckStatus::Ok,
        detail: String::new(),
        persisted: true,
    };
    assert!(apply_user_maint_action_ack(
        act_to_fixed,
        &ack_ok,
        false,
        1.5,
        &mut engine,
        &mut storage,
    ));
    let post_ok = engine.vehicle_telemetry().maint_schedules;
    assert!(!post_ok.oil_flexible);
    assert_eq!(
        post_ok.slot(MaintenanceServiceId::Oil).last_reset_odo_km,
        Some(98_000)
    );
    assert_eq!(
        post_ok.slot(MaintenanceServiceId::Oil).last_reset_utc_day,
        Some(20_800)
    );
    assert_eq!(
        storage
            .settings()
            .maintenance_schedules
            .oil
            .last_reset_odo_km,
        Some(98_000)
    );
    maybe_sync_maint_cluster_plan(&mut mzd, &mut ack_tracker, &engine, motion, &mut maint_sync);
    let sent = drain_maint_cmds(&mut srv_conn);
    assert!(
        sent.iter()
            .any(|m| m.action == mzd_protocol::MAINT_ACTION_SET_SCHEDULED_DIST)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn m2_safety_rx_hydration_echo_guard_invalid_value_tightening_and_batt_soc_plumbing() {
    use greenlight_kodo::state::{KodoInput, LdwsSensitivityMode, vehicle_setting_key_slot};
    use mzd_protocol::{
        AckStatus, EEM_VALID_BATT_SOC, EnergyEconomyEvent, VehicleSettingKey, VehicleSettingValue,
    };
    use std::time::Instant;

    let mut veh = KodoVehicleState::default();
    let mut guard = VehicleStateEchoGuard::default();
    let t0 = Instant::now();

    // 1. Live RX hydration updates keys 32..=39 directly on KodoVehicleState.
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        VehicleSettingKey::SbsWarningDistance,
        &VehicleSettingValue::Int(1),
        t0,
    ));
    assert_eq!(veh.bcm_value(VehicleSettingKey::SbsWarningDistance), 1);
    assert!(guard.apply_hal_vehicle_setting(
        &mut veh,
        VehicleSettingKey::LdwsTiming,
        &VehicleSettingValue::Int(1),
        t0,
    ));
    assert_eq!(veh.bcm_value(VehicleSettingKey::LdwsTiming), 1);

    // 2. InvalidValue ACK on SbsWarningDistance(2) tightens bcm_max_values to 1 and reverts value.
    guard.on_local_bcm_tracked(
        &mut veh,
        101,
        VehicleSettingKey::SbsWarningDistance,
        VehicleSettingValue::Int(2),
        t0,
    );
    assert_eq!(veh.bcm_value(VehicleSettingKey::SbsWarningDistance), 2);
    let (_, status, changed) = guard
        .on_bcm_ack(&mut veh, 101, AckStatus::InvalidValue)
        .expect("tracked SbsWarningDistance ACK");
    assert_eq!(status, AckStatus::InvalidValue);
    assert!(changed);
    assert_eq!(veh.bcm_value(VehicleSettingKey::SbsWarningDistance), 1);
    assert_eq!(
        veh.bcm_max_values
            [vehicle_setting_key_slot(VehicleSettingKey::SbsWarningDistance).unwrap()],
        1
    );

    // InvalidValue ACK on SbsWarningDistance(1) must NOT collapse bcm_max_values below 1.
    guard.on_local_bcm_tracked(
        &mut veh,
        103,
        VehicleSettingKey::SbsWarningDistance,
        VehicleSettingValue::Int(1),
        t0,
    );
    let _ = guard.on_bcm_ack(&mut veh, 103, AckStatus::InvalidValue);
    assert_eq!(
        veh.bcm_max_values
            [vehicle_setting_key_slot(VehicleSettingKey::SbsWarningDistance).unwrap()],
        1
    );

    // 3. InvalidValue ACK on LdwsWarningSensitivity(1) switches mode to TwoStepNoMedium & reverts,
    //    and survives a subsequent HalHello rebroadcast without LdwsTiming.
    assert_eq!(veh.ldws_sens_mode, LdwsSensitivityMode::ThreeStep);
    guard.on_local_bcm_tracked(
        &mut veh,
        102,
        VehicleSettingKey::LdwsWarningSensitivity,
        VehicleSettingValue::Int(1),
        t0,
    );
    let (_, status2, changed2) = guard
        .on_bcm_ack(&mut veh, 102, AckStatus::InvalidValue)
        .expect("tracked LdwsWarningSensitivity ACK");
    assert_eq!(status2, AckStatus::InvalidValue);
    assert!(changed2);
    assert_eq!(veh.ldws_sens_mode, LdwsSensitivityMode::TwoStepNoMedium);
    assert_eq!(veh.bcm_value(VehicleSettingKey::LdwsWarningSensitivity), 2);

    let rebroadcast = mzd_protocol::HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: false,
        hud_support: mzd_protocol::CapabilitySupport::Unsupported,
        hud_live_tx_enabled: false,
        bose_amp: false,
        max_volume: 63,
        region: mzd_protocol::VehicleRegion::Unknown,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: 0,
        audio_eq: Vec::new(),
        vehicle_settings: vec![
            VehicleSettingKey::LdwsWarningSensitivity.verified_descriptor(true),
            VehicleSettingKey::WalkAwayLock.verified_descriptor(true),
        ],
        guest_storage: mzd_protocol::GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: mzd_protocol::GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };
    veh.apply_hal_hello_capabilities(&rebroadcast);
    assert_eq!(veh.ldws_sens_mode, LdwsSensitivityMode::TwoStepNoMedium);

    // 4. EnergyEconomyEvent with EEM_VALID_BATT_SOC hydrates KodoEngine telemetry cleanly.
    let mut engine = KodoEngine::new_live();
    engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_BATT_SOC,
            battery_soc_pct_x10: 642,
            ..EnergyEconomyEvent::default()
        }),
        1.0,
    );
    assert_eq!(engine.vehicle_telemetry().batt_soc_pct_x10(), Some(642));
    assert!((engine.vehicle_telemetry().batt_soc_pct().unwrap() - 64.2).abs() < 1e-4);
}
