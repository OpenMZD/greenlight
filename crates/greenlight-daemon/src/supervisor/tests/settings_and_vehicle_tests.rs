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
    apply_canonical_setting_change, apply_user_maint_action_ack, enter_boot_menu_ack_error_notice,
    hydrate_kodo_and_subsys_from_settings, maint_action_ack_error_notice,
    reboot_stock_ack_error_notice, volume_action_to_hal_cmds,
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
    GUEST_CAP_BT_PAIRING_EVENTS, GUEST_CAP_EXTENDED_TELEMETRY, GUEST_CAP_REVERSE_RENDER, HalAck,
    HalCommand, INPUT_FLAG_STEALTH_DARK, INPUT_FLAG_WAKE_CONSUMED, MAINT_ACTION_RESET_OIL_CHANGE,
    MaintenanceAction, NightModePolicy, RadioBand, VehicleSettingKey as MzdVehicleSettingKey,
    VehicleSettingValue,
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
}
