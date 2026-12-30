//! Unit tests for user-facing Settings -> System -> Wi-Fi & Updates (`NavRoute::SettingsWifi`),
//! strictly dev-only 7-tap Developer Options (`NavRoute::SettingsDeveloper`),
//! Zero-Box V2-Q/V3-H QR setup lifecycle, ADB-style SSH Key/CA approval modal & 60 s window,
//! parked/driving/Reverse fail-closed interlocks, and daemon hydration.

use mzd_protocol::VehicleGear;

use super::*;
use crate::layout::{HIT_DEV_QR_ACTION, HIT_TOP_BACK_GROUP_TITLE};
use crate::qr::QrEcLevel;

fn open_system_pane(eng: &mut KodoEngine, t: f64) -> usize {
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t + 0.05,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.10);
    assert_eq!(eng.frame().set_cat_idx, CAT_SYSTEM);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    eng.active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemOsVersion)
        .expect("SystemOsVersion row must exist in Settings -> System")
}

fn open_wifi_and_updates(eng: &mut KodoEngine, start_t: f64) -> f64 {
    let _ = open_system_pane(eng, start_t);
    let t = start_t + 0.15;
    assert_eq!(
        eng.active_settings_rows()[0].id,
        SettingRowId::SystemWifiAndUpdates
    );
    assert_eq!(eng.frame().set_row_idx, 0);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    t + 0.10
}

fn unlock_and_open_dev_options(eng: &mut KodoEngine, start_t: f64) -> f64 {
    let ver_idx = open_system_pane(eng, start_t);
    let mut t = start_t + 0.2;
    for _ in 0..ver_idx {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
        t += 0.02;
    }
    for _ in 0..DEV_VERSION_UNLOCK_TAPS {
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        t += 0.10;
    }
    assert!(eng.dev_state().enabled);
    let _ = eng.drain_actions().count();
    let dev_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("Developer Options row inserted after 7 taps");
    let delta = (dev_idx as isize - eng.frame().set_row_idx as isize) as i8;
    if delta != 0 {
        eng.handle_input(KodoInput::CommanderRotate(delta), t);
        t += 0.05;
    }
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
    t + 0.10
}

fn sample_qr_v2q_waiting() -> DevWifiSetupUi {
    DevWifiSetupUi {
        phase: DevQrPhase::Waiting,
        url: StackStr::from_str_trunc("HTTP://192.168.100.1"),
        ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        host_port: StackStr::new(),
        saved_ssid: StackStr::new(),
        ssh_configured: false,
        error: StackStr::new(),
    }
}

fn sample_qr_v3h_waiting() -> DevWifiSetupUi {
    DevWifiSetupUi {
        phase: DevQrPhase::Waiting,
        url: StackStr::from_str_trunc("http://192.168.100.1:8790/COMPANION"),
        ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        host_port: StackStr::new(),
        saved_ssid: StackStr::new(),
        ssh_configured: false,
        error: StackStr::new(),
    }
}

fn sample_qr_legacy_waiting() -> DevWifiSetupUi {
    DevWifiSetupUi {
        phase: DevQrPhase::Waiting,
        url: StackStr::from_str_trunc("http://192.168.100.1:8790/?mode=setup"),
        ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        host_port: StackStr::new(),
        saved_ssid: StackStr::new(),
        ssh_configured: false,
        error: StackStr::new(),
    }
}

fn sample_ssh_key_prompt(request_id: u64, is_ca_cert: bool) -> KodoInput {
    KodoInput::DevSshAuthPrompt {
        request_id,
        is_ca_cert,
        key_type: StackStr::from_str_trunc(if is_ca_cert {
            "ssh-ed25519-cert-v01"
        } else {
            "ssh-ed25519"
        }),
        fingerprint: StackStr::from_str_trunc("SHA256:xY9kLmNoPqRsTuVwXyZ0123456789AbCdEfGhIjKlMn"),
        principal_hint: StackStr::from_str_trunc(if is_ca_cert {
            "root@workstation"
        } else {
            "laptop"
        }),
    }
}

fn notice_str(eng: &KodoEngine) -> &str {
    eng.frame().status_notice.as_str()
}

#[test]
fn wifi_and_updates_visible_by_default_carplay_jump_and_toggles() {
    let mut eng = wake_engine();
    assert!(!eng.dev_state().enabled);
    assert!(
        eng.settings_cats()[CAT_SYSTEM]
            .rows
            .iter()
            .any(|r| r.id == SettingRowId::SystemWifiAndUpdates),
        "Wi-Fi & Updates must be visible in System for all owners by default"
    );

    let t = open_wifi_and_updates(&mut eng, 2.0);
    assert_eq!(eng.nav_stack().depth(), 3);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    let layout = eng.settings_list_layout();
    assert_eq!(layout.row_top, 114.0);
    assert_eq!(layout.row_pitch, 70.0);

    // Unconfigured: 4 zero-scroll rows (Forget Saved Wi-Fi hidden until >= 1 network saved)
    let rows = eng.active_settings_rows();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].id, SettingRowId::WifiCarPlay);
    assert_eq!(rows[1].id, SettingRowId::DevHomeWifiSetup);
    assert_eq!(rows[2].id, SettingRowId::WifiAutoDownloadUpdates);
    assert_eq!(rows[3].id, SettingRowId::WifiShareDiagnostics);
    if let SettingKind::Action { hint, .. } = rows[0].kind {
        assert_eq!(hint.as_str(), "Phones  ›");
    } else {
        panic!("Row 0 CarPlay Wi-Fi must be SettingKind::Action");
    }
    if let SettingKind::Action { hint, .. } = rows[1].kind {
        assert_eq!(hint.as_str(), "›");
    } else {
        panic!("Row 1 Internet Wi-Fi Setup must be SettingKind::Action");
    }
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Car's own Wi-Fi for Wireless CarPlay · opens Phones")
    );

    // Row 0: CarPlay Wi-Fi jumps straight into Settings -> Phones
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(
        eng.nav_stack().top(),
        NavRoute::Settings(SettingCategoryId::CarPlay)
    );
    assert_eq!(eng.frame().set_cat_idx, CAT_CARPLAY);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);

    // Return to System -> Wi-Fi & Updates
    let t = open_wifi_and_updates(&mut eng, t + 0.2);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Home & hotspot Wi-Fi for software updates and diagnostics")
    );

    // Row 2: Auto-Download Updates toggle emits SetAutoDownloadUpdates
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.05);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Downloads signed updates on Auto Wi-Fi · installs parked")
    );
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SetAutoDownloadUpdates { enabled: true }]
    );

    // Row 3: Share Diagnostics toggle emits SetDevAutoUploadLogs
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.12);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Scrubbed logs on Auto Wi-Fi · no GPS, names, passwords, or VIN")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.15);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SetDevAutoUploadLogs { enabled: true }]
    );
}

#[test]
fn wifi_and_updates_forget_saved_wifi_works_without_dev_mode_and_restores_focus() {
    let mut eng = wake_engine();
    let t = open_wifi_and_updates(&mut eng, 2.0);

    // Hydrate 2 saved networks AND 2 trusted SSH keys while developer_mode == false ->
    // Row 4 Forget Saved Wi-Fi appears, and confirming Forget preserves SSH state untouched!
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: false,
            auto_download_updates: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
            saved_network_count: 2,
            ssh_configured: true,
            trusted_ssh_count: 2,
            queued_drives: 0,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        }),
        t,
    );
    assert!(!eng.dev_state().enabled);
    assert_eq!(eng.active_settings_rows().len(), 5);
    assert_eq!(
        eng.active_settings_rows()[4].id,
        SettingRowId::DevForgetHomeWifi
    );
    if let SettingKind::Action { hint, .. } = eng.active_settings_rows()[1].kind {
        assert_eq!(hint.as_str(), "›");
    }

    // Row 4: Forget Saved Wi-Fi opens destructive confirm defaulting to Cancel even with dev off
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.05);
    assert_eq!(eng.frame().set_row_idx, 4);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Removes all saved home & hotspot networks and certificates")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    assert!(!eng.frame().confirm.focus_right);
    assert!(!ConfirmKind::ForgetHomeWifi.is_destructive_action(0));
    assert!(ConfirmKind::ForgetHomeWifi.is_destructive_action(1));

    // Confirm Forget -> emits ForgetDevHomeWifi, drops Row 4 cleanly, clamps focus to Row 3,
    // and leaves trusted SSH key count untouched (Wi-Fi-only forget).
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.10);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::ForgetDevHomeWifi]
    );
    assert_eq!(eng.active_settings_rows().len(), 4);
    assert_eq!(eng.frame().set_row_idx, 3);
    assert!(eng.dev_state().ssh_configured);
    assert_eq!(eng.dev_state().trusted_ssh_count, 2);

    // Top-left `< Wi-Fi & Updates` header tap returns to Settings -> System focused on row 0
    let hx = 0.5 * (HIT_TOP_BACK_GROUP_TITLE.x0 + HIT_TOP_BACK_GROUP_TITLE.x1);
    let hy = 0.5 * (HIT_TOP_BACK_GROUP_TITLE.y0 + HIT_TOP_BACK_GROUP_TITLE.y1);
    tap_at(&mut eng, hx, hy, t + 0.20, t + 0.25);
    assert_eq!(
        eng.nav_stack().top(),
        NavRoute::Settings(SettingCategoryId::System)
    );
    assert_eq!(
        eng.active_settings_rows()[eng.frame().set_row_idx].id,
        SettingRowId::SystemWifiAndUpdates
    );
}

#[test]
fn dev_options_hidden_by_default_and_7_tap_unlock_with_rolling_window() {
    let mut eng = wake_engine();
    assert!(!eng.dev_state().enabled);
    let initial_cats = eng.settings_cats().len();
    assert!(
        eng.settings_cats()[CAT_SYSTEM]
            .rows
            .iter()
            .all(|r| r.id != SettingRowId::SystemDeveloperOptions),
        "Developer Options must be hidden until unlocked"
    );

    let ver_idx = open_system_pane(&mut eng, 2.0);
    let mut t = 2.2;
    for _ in 0..ver_idx {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
        t += 0.02;
    }
    assert_eq!(
        eng.active_settings_rows()[eng.frame().set_row_idx].id,
        SettingRowId::SystemOsVersion
    );

    // Taps 1..3 are silent
    for _ in 0..3 {
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        assert!(notice_str(&eng).is_empty());
        t += 0.1;
    }
    // Tap 4 shows countdown "3 more taps for Developer Options"
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(notice_str(&eng), "3 more taps for Developer Options");

    // Rolling 3.0 s window expires -> tap count resets cleanly
    t = step_frames(&mut eng, 200, 1.0 / 60.0, t);
    assert_eq!(eng.dev_state().version_tap_count, 0);

    // Touch taps 1..7 on SystemOsVersion row unlock cleanly
    let layout = eng.settings_list_layout();
    let row_y = layout.row_top + (ver_idx as f32) * layout.row_pitch - eng.frame().set_scroll_y;
    let _ = eng.drain_actions().count();
    for tap_n in 1..=7u8 {
        tap_at(&mut eng, 400.0, row_y, t, t + 0.05);
        t += 0.12;
        match tap_n {
            1..=3 => assert!(notice_str(&eng).is_empty()),
            4 => assert_eq!(notice_str(&eng), "3 more taps for Developer Options"),
            5 => assert_eq!(notice_str(&eng), "2 more taps for Developer Options"),
            6 => assert_eq!(notice_str(&eng), "1 more tap for Developer Options"),
            7 => assert_eq!(notice_str(&eng), "Developer Options enabled"),
            _ => unreachable!(),
        }
    }

    assert!(eng.dev_state().enabled);
    assert_eq!(
        eng.settings_cats().len(),
        initial_cats,
        "Unlocking Developer Options must add zero new top-level tabs"
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SetDeveloperMode { enabled: true }]
    );
    let rows = eng.active_settings_rows();
    let dev_pos = rows
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions inserted");
    let boot_pos = rows
        .iter()
        .position(|r| r.id == SettingRowId::SystemBootOptions)
        .expect("SystemBootOptions present");
    assert_eq!(
        dev_pos + 1,
        boot_pos,
        "Inserted directly above Boot Options"
    );

    // In Live-USB Try mode, Developer Options stays right above Return to Mazda Connect
    eng.set_live_usb_try(true);
    let rows_usb = eng.active_settings_rows();
    let dev_pos_usb = rows_usb
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions preserved in Live-USB mode");
    let ret_pos = rows_usb
        .iter()
        .position(|r| r.id == SettingRowId::SystemRebootStock)
        .expect("SystemRebootStock present in Live-USB mode");
    assert_eq!(dev_pos_usb + 1, ret_pos);
}

#[test]
fn dev_options_authorize_ssh_direct_without_home_wifi() {
    let mut eng = wake_engine();
    let t = unlock_and_open_dev_options(&mut eng, 2.0);

    // Row 1 (Authorize New SSH Key) is directly available while parked in Dev Mode (no Home Wi-Fi required)
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DevAuthorizeSsh),
        None
    );
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::OpenDevSshAuthWindow {
            duration_secs: DEV_SSH_AUTH_WINDOW_DEFAULT_SECS
        }]
    );
    if let SettingKind::Action { hint, .. } = eng.active_settings_rows()[1].kind {
        assert_eq!(hint.as_str(), "Open · 60s");
    } else {
        panic!("DevAuthorizeSsh must be SettingKind::Action");
    }

    // Standing SSH update with Home Wi-Fi Off preserves the 60 s window and shows reachable IPs
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Off,
            ip_addr: StackStr::new(),
            reachable_ips: StackStr::from_str_trunc("10.20.30.40 · 192.168.100.1"),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 59,
            trusted_ssh_count: Some(0),
        }),
        t + 0.03,
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("ssh root@ 10.20.30.40 · 192.168.100.1 · 0 trusted")
    );

    // Standing SSH start failure surfaces directly on Row 1 while Row 0 stays calmly Off
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Off,
            ip_addr: StackStr::new(),
            reachable_ips: StackStr::new(),
            error: StackStr::new(),
            ssh_auth_error: StackStr::from_str_trunc("SSH start: sshd binary missing"),
            auth_window_remaining_s: 0,
            trusted_ssh_count: Some(0),
        }),
        t + 0.05,
    );
    assert_eq!(eng.dev_state().live_ssh_state, DevLiveSshState::Off);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("SSH start: sshd binary missing")
    );
    // Re-tapping Authorize New SSH Key clears the stale Row 1 error immediately
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert!(eng.dev_state().ssh_auth_error.is_empty());
}

#[test]
fn dev_options_strictly_three_dev_rows_ssh_enable_first_badge_and_upload() {
    let mut eng = wake_engine();
    let mut t = unlock_and_open_dev_options(&mut eng, 2.0);

    assert_eq!(eng.nav_stack().depth(), 3);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
    let rows = eng.active_settings_rows();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].id, SettingRowId::DevLiveSshDebug);
    assert_eq!(rows[1].id, SettingRowId::DevAuthorizeSsh);
    assert_eq!(rows[2].id, SettingRowId::DevUploadLogsNow);

    // Hydrate configured Wi-Fi + 3 queued drives
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_download_updates: false,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
            saved_network_count: 1,
            ssh_configured: false,
            trusted_ssh_count: 0,
            queued_drives: 3,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        }),
        t + 0.05,
    );
    assert_eq!(eng.active_settings_rows().len(), 3);

    // Row 0: Enable Home Wi-Fi SSH Debug
    assert_eq!(eng.frame().set_row_idx, 0);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SetDevLiveSshDebug { enabled: true }]
    );
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.42"),
            reachable_ips: StackStr::new(),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 0,
            trusted_ssh_count: Some(2),
        }),
        t + 0.12,
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DevAuthorizeSsh),
        None
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("ssh root@198.51.100.42 · tap or drive for CarPlay AP")
    );

    // Row 1: Authorize New SSH Key opens 60 s window and ticks down cleanly
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.15);
    assert_eq!(eng.frame().set_row_idx, 1);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("SSH on 198.51.100.42 · 2 trusted keys/CAs")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.18);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::OpenDevSshAuthWindow {
            duration_secs: DEV_SSH_AUTH_WINDOW_DEFAULT_SECS
        }]
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("ssh root@198.51.100.42 now · 2 trusted keys/CAs")
    );
    if let SettingKind::Action { hint, .. } = eng.active_settings_rows()[1].kind {
        assert_eq!(hint.as_str(), "Open · 60s");
    } else {
        panic!("DevAuthorizeSsh must be SettingKind::Action");
    }
    t = step_frames(&mut eng, 121, 1.0 / 60.0, t + 0.20);
    if let SettingKind::Action { hint, .. } = eng.active_settings_rows()[1].kind {
        assert_eq!(hint.as_str(), "Open · 58s");
    }

    // Row 2: Upload Diagnostics Now live hints & footer across all upload states
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.05);
    assert_eq!(eng.frame().set_row_idx, 2);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("3 drives queued · uses any saved slot while parked")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::TriggerDevUploadNow]
    );
    eng.handle_input(
        KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
            state: DevUploadState::Uploading,
            queued_drives: 3,
            last_upload_age: StackStr::new(),
            detail: StackStr::new(),
        }),
        t + 0.10,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert!(eng.drain_actions().next().is_none());

    eng.handle_input(
        KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
            state: DevUploadState::Uploaded,
            queued_drives: 0,
            last_upload_age: StackStr::from_str_trunc("2m ago"),
            detail: StackStr::new(),
        }),
        t + 0.15,
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Uploaded 2m ago · uses any saved slot while parked")
    );

    // Top-left `< Developer Options` header tap returns to Settings -> System focused on Developer Options
    let hx = 0.5 * (HIT_TOP_BACK_GROUP_TITLE.x0 + HIT_TOP_BACK_GROUP_TITLE.x1);
    let hy = 0.5 * (HIT_TOP_BACK_GROUP_TITLE.y0 + HIT_TOP_BACK_GROUP_TITLE.y1);
    tap_at(&mut eng, hx, hy, t + 0.25, t + 0.30);
    assert_eq!(
        eng.nav_stack().top(),
        NavRoute::Settings(SettingCategoryId::System)
    );
    assert_eq!(
        eng.active_settings_rows()[eng.frame().set_row_idx].id,
        SettingRowId::SystemDeveloperOptions
    );
}

#[test]
fn dev_adb_ssh_approval_modal_decisions_ca_cert_and_fail_closed_interlocks() {
    let mut eng = wake_engine();
    let t = unlock_and_open_dev_options(&mut eng, 2.0);

    // Activate Home Wi-Fi SSH Debug
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.55"),
            reachable_ips: StackStr::new(),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 60,
            trusted_ssh_count: Some(0),
        }),
        t,
    );

    // 1. Regular key prompt defaults focus to 0 (Deny), 3 actions
    eng.handle_input(sample_ssh_key_prompt(101, false), t + 0.05);
    let active = eng.frame().confirm.active.expect("ApproveSshKey active");
    assert_eq!(active.action_count(), 3);
    assert_eq!(eng.frame().confirm.focus_idx, 0);

    // Rotate -> Allow Once (idx 1) -> Push emits AllowOnce
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.08);
    assert_eq!(eng.frame().confirm.focus_idx, 1);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RespondDevSshAuth {
            request_id: 101,
            decision: SshAuthDecision::AllowOnce,
        }]
    );

    // 2. OpenSSH CA cert prompt -> idx 2 (Trust This CA) emits AlwaysAllow
    eng.handle_input(sample_ssh_key_prompt(102, true), t + 0.15);
    eng.handle_input(KodoInput::CommanderRotate(2), t + 0.18);
    assert_eq!(eng.frame().confirm.focus_idx, 2);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.20);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RespondDevSshAuth {
            request_id: 102,
            decision: SshAuthDecision::AlwaysAllow,
        }]
    );

    // 3. Back cancels with Deny; superseding 103 with 104 denies 103; Dismissed clears 104 silently
    eng.handle_input(sample_ssh_key_prompt(103, false), t + 0.25);
    eng.handle_input(sample_ssh_key_prompt(104, false), t + 0.28);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RespondDevSshAuth {
            request_id: 103,
            decision: SshAuthDecision::Deny,
        }]
    );
    eng.handle_input(
        KodoInput::DevSshAuthPromptDismissed { request_id: 999 },
        t + 0.30,
    );
    assert!(eng.frame().confirm.active.is_some());
    eng.handle_input(
        KodoInput::DevSshAuthPromptDismissed { request_id: 104 },
        t + 0.32,
    );
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.drain_actions().next().is_none());

    // 4. Reverse gear dismisses active SSH prompt at 0 ms with Deny + disables Live SSH Debug
    eng.handle_input(sample_ssh_key_prompt(105, false), t + 0.35);
    assert!(eng.frame().confirm.active.is_some());
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.40);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.screen, Screen::Reverse);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![
            KodoAction::RespondDevSshAuth {
                request_id: 105,
                decision: SshAuthDecision::Deny,
            },
            KodoAction::SetDevLiveSshDebug { enabled: false },
        ]
    );

    // Arriving while in Reverse immediately denies without opening modal
    eng.handle_input(sample_ssh_key_prompt(106, true), t + 0.42);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RespondDevSshAuth {
            request_id: 106,
            decision: SshAuthDecision::Deny,
        }]
    );

    // Exit Reverse -> open prompt -> shift to Drive -> immediately denies and dismisses
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.50);
    eng.handle_input(sample_ssh_key_prompt(107, false), t + 0.52);
    assert!(eng.frame().confirm.active.is_some());
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t + 0.55,
    );
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RespondDevSshAuth {
            request_id: 107,
            decision: SshAuthDecision::Deny,
        }]
    );

    // 5. Back cancels active SSH prompt with Deny; Sleep also denies cleanly
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        t + 0.60,
    );
    eng.handle_input(sample_ssh_key_prompt(108, false), t + 0.62);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.65);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RespondDevSshAuth {
            request_id: 108,
            decision: SshAuthDecision::Deny,
        }]
    );
    eng.handle_input(sample_ssh_key_prompt(109, true), t + 0.70);
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t + 0.72);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RespondDevSshAuth {
            request_id: 109,
            decision: SshAuthDecision::Deny,
        }]
    );
}

#[test]
fn wifi_qr_setup_v2q_v3h_fallback_saved_auto_return_and_cancel_paths() {
    let mut eng = wake_engine();
    assert!(!eng.dev_state().enabled);
    let mut t = open_wifi_and_updates(&mut eng, 2.0);

    // Open Internet Wi-Fi Setup QR from Wi-Fi & Updates Row 1 (no developer mode required!)
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.05);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    assert_eq!(eng.nav_stack().depth(), 4);
    assert!(
        eng.dev_state().qr.host_port.is_empty(),
        "QR host_port must start empty instead of hardcoding an IP"
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StartDevWifiSetup]
    );

    // 1. Compact Port-80 Alphanumeric URL -> V2-Q (25x25) + dynamic host extraction
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(sample_qr_v2q_waiting()),
        t + 0.10,
    );
    assert_eq!(eng.dev_state().qr.matrix.dim, 25);
    assert_eq!(eng.dev_state().qr.matrix.ec_level, QrEcLevel::Q);
    assert_eq!(eng.dev_state().qr.host_port.as_str(), "192.168.100.1");
    assert_eq!(eng.dev_state().qr.ap_ssid.as_str(), "Mazda-Greenlight-8F3A");

    // 2. 34-char Alphanumeric URL with lowercase scheme -> normalized V3-H (29x29)
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(sample_qr_v3h_waiting()),
        t + 0.12,
    );
    assert_eq!(eng.dev_state().qr.matrix.dim, 29);
    assert_eq!(eng.dev_state().qr.matrix.ec_level, QrEcLevel::H);
    assert_eq!(eng.dev_state().qr.host_port.as_str(), "192.168.100.1:8790");

    // 3. Legacy query-string URL -> byte-mode V3-M fallback (29x29, EC-M)
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(sample_qr_legacy_waiting()),
        t + 0.14,
    );
    assert_eq!(eng.dev_state().qr.matrix.dim, 29);
    assert_eq!(eng.dev_state().qr.matrix.ec_level, QrEcLevel::M);
    assert_eq!(eng.dev_state().qr.host_port.as_str(), "192.168.100.1:8790");

    // Touch tap on Cancel closes cleanly back to SettingsWifi Row 1 with single StopDevWifiSetup
    let cx = 0.5 * (HIT_DEV_QR_ACTION.x0 + HIT_DEV_QR_ACTION.x1);
    let cy = 0.5 * (HIT_DEV_QR_ACTION.y0 + HIT_DEV_QR_ACTION.y1);
    tap_at(&mut eng, cx, cy, t + 0.20, t + 0.25);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    assert_eq!(eng.frame().set_row_idx, 1);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StopDevWifiSetup]
    );

    // Stale Waiting packet after Cancel is ignored (phase remains Inactive)
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(sample_qr_v2q_waiting()),
        t + 0.30,
    );
    assert_eq!(eng.dev_state().qr.phase, DevQrPhase::Inactive);

    // Re-open, receive Saved -> updates configured_ssid/saved_network_count, holds 1.6 s, auto-returns
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.40);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Saved,
            saved_ssid: StackStr::from_str_trunc("HomeLab-5G"),
            ssh_configured: true,
            ..DevWifiSetupUi::default()
        }),
        t + 0.45,
    );
    assert_eq!(eng.dev_state().configured_ssid.as_str(), "HomeLab-5G");
    assert_eq!(eng.dev_state().saved_network_count, 1);
    assert!(eng.dev_state().ssh_configured);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);

    // Advance 1.7 s -> auto-returns to SettingsWifi with single StopDevWifiSetup
    t = step_frames(&mut eng, 105, 1.0 / 60.0, t + 0.50);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StopDevWifiSetup]
    );

    // Re-open and step past 5+ minutes while parked: QR screen MUST NEVER time out on its own!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    let _ = eng.drain_actions().count();
    let _ = step_frames(&mut eng, 10_000, 0.035, t + 0.15);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    assert!(eng.dev_state().qr.session_active);
    assert!(eng.drain_actions().next().is_none());
}

#[test]
fn wifi_qr_and_ssh_fail_closed_on_driving_reverse_sleep_and_departure() {
    let mut eng = wake_engine();
    let t = open_wifi_and_updates(&mut eng, 2.0);

    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_download_updates: false,
            auto_upload_logs: false,
            configured_ssid: StackStr::from_str_trunc("HomeNet"),
            saved_network_count: 1,
            ssh_configured: true,
            trusted_ssh_count: 1,
            queued_drives: 0,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight"),
        }),
        t,
    );
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.10"),
            reachable_ips: StackStr::new(),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 30,
            trusted_ssh_count: Some(1),
        }),
        t + 0.05,
    );

    // Open QR setup, then shift into Drive -> BOTH QR setup AND Live SSH tear down cleanly
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.10);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    let _ = eng.drain_actions().count();

    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t + 0.20,
    );
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    assert_eq!(eng.dev_state().live_ssh_state, DevLiveSshState::Off);
    assert_eq!(eng.dev_state().ssh_auth_window_s, 0.0);
    assert_eq!(notice_str(&eng), "Wi-Fi setup closed while driving");
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![
            KodoAction::StopDevWifiSetup,
            KodoAction::SetDevLiveSshDebug { enabled: false },
        ]
    );

    // While unparked, all parked-only rows show "Park Required" and block activation
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DevHomeWifiSetup),
        Some("Park Required")
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DevUploadLogsNow),
        Some("Park Required")
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DevLiveSshDebug),
        Some("Park Required")
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DevAuthorizeSsh),
        Some("Park Required")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.25);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    assert!(eng.drain_actions().next().is_none());

    // Shift back to Park -> open QR + active SSH -> FMVSS 111 Reverse tears both down at 0 ms
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        t + 0.30,
    );
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.11"),
            reachable_ips: StackStr::new(),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 0,
            trusted_ssh_count: Some(1),
        }),
        t + 0.32,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.35);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    let _ = eng.drain_actions().count();

    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.40);
    assert_eq!(eng.screen, Screen::Reverse);
    assert_eq!(eng.dev_state().live_ssh_state, DevLiveSshState::Off);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![
            KodoAction::StopDevWifiSetup,
            KodoAction::SetDevLiveSshDebug { enabled: false },
        ]
    );

    // Exiting Reverse returns to SettingsWifi (never back to closed QR screen)
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.50);
    assert_eq!(eng.screen, Screen::Settings);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);

    // Re-open QR then go Home -> single StopDevWifiSetup emitted and QR dismissed
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.55);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.60);
    assert_eq!(eng.screen, Screen::Home);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StopDevWifiSetup]
    );

    // Re-enter Wi-Fi & Updates + QR then ACC sleep -> tears down QR cleanly
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.65);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.70);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.72);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.75);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t + 0.80);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StopDevWifiSetup]
    );
}

#[test]
fn dev_sync_snapshot_disabling_dev_mode_closes_dev_only_but_preserves_wifi_and_updates() {
    let mut eng = wake_engine();
    let t = unlock_and_open_dev_options(&mut eng, 2.0);
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.42"),
            reachable_ips: StackStr::new(),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 60,
            trusted_ssh_count: Some(1),
        }),
        t,
    );
    eng.handle_input(sample_ssh_key_prompt(201, false), t + 0.02);
    let _ = eng.drain_actions().count();

    // Disabling developer_mode closes Developer Options, denies SSH prompt, stops Live SSH
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: false,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
            saved_network_count: 1,
            ..DevSyncConfigUi::default()
        }),
        t + 0.05,
    );
    assert!(!eng.dev_state().enabled);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.nav_stack().top(),
        NavRoute::Settings(SettingCategoryId::System)
    );
    assert!(
        eng.active_settings_rows()
            .iter()
            .all(|r| r.id != SettingRowId::SystemDeveloperOptions)
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![
            KodoAction::RespondDevSshAuth {
                request_id: 201,
                decision: SshAuthDecision::Deny,
            },
            KodoAction::SetDevLiveSshDebug { enabled: false },
        ]
    );

    // User-facing Wi-Fi & Updates + Forget Saved Wi-Fi remain open when developer_mode == false
    let t2 = open_wifi_and_updates(&mut eng, t + 0.2);
    eng.handle_input(KodoInput::CommanderRotate(4), t2);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t2 + 0.02);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: false,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
            saved_network_count: 1,
            ..DevSyncConfigUi::default()
        }),
        t2 + 0.05,
    );
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
}

#[test]
fn wifi_footer_tap_safety_forget_confirm_dismissals_and_oversized_qr_clears_matrix() {
    let mut eng = wake_engine();
    let mut t = open_wifi_and_updates(&mut eng, 2.0);
    let configured = DevSyncConfigUi {
        developer_mode: false,
        auto_download_updates: true,
        auto_upload_logs: true,
        configured_ssid: StackStr::from_str_trunc("GarageNet"),
        saved_network_count: 1,
        ssh_configured: false,
        trusted_ssh_count: 0,
        queued_drives: 0,
        ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight"),
    };
    eng.handle_input(KodoInput::DevSyncConfigSnapshot(configured), t);
    t = step_frames(&mut eng, 10, 1.0 / 60.0, t + 0.05);
    assert_eq!(eng.active_settings_rows().len(), 5);

    // Tapping contextual footer whisper at (400, 448) or feather edge (400, 438) never activates Row 4
    tap_at(&mut eng, 400.0, 448.0, t + 0.02, t + 0.06);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().set_row_idx, 0);
    tap_at(&mut eng, 400.0, 438.0, t + 0.10, t + 0.14);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().set_row_idx, 0);

    // 1. Leaving Settings dismisses ForgetHomeWifi
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.20);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.22);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.26);
    assert!(eng.frame().confirm.active.is_none());

    // 2. FocusSettingsCategory dismisses ForgetHomeWifi
    let t = open_wifi_and_updates(&mut eng, t + 0.35);
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.02);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Audio),
        t + 0.08,
    );
    assert!(eng.frame().confirm.active.is_none());

    // 3. DevSyncConfigSnapshot clearing saved networks dismisses ForgetHomeWifi
    let t = open_wifi_and_updates(&mut eng, t + 0.15);
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.02);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            configured_ssid: StackStr::new(),
            saved_network_count: 0,
            ..configured
        }),
        t + 0.08,
    );
    assert!(eng.frame().confirm.active.is_none());

    // 4. Over-capacity (>62 B) URL clears any previously encoded QR matrix instead of leaving stale QR
    eng.handle_input(KodoInput::CommanderRotate(-2), t + 0.12); // Row 1 Internet Wi-Fi Setup
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.14);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(sample_qr_v2q_waiting()),
        t + 0.16,
    );
    assert_eq!(eng.dev_state().qr.matrix.dim, 25);
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Waiting,
            url: StackStr::from_str_trunc(
                "http://192.168.100.1:8790/?t=0123456789abcdefghijklmnopqrstuvwxyzABC",
            ),
            ..DevWifiSetupUi::default()
        }),
        t + 0.18,
    );
    assert_eq!(
        eng.dev_state().qr.matrix.dim,
        0,
        "Over-capacity >62 B URL must clear stale QR matrix"
    );
    assert!(
        eng.dev_state().qr.encode_failed,
        "Over-capacity >62 B URL must set encode_failed so left stage shows 'QR unavailable'"
    );
}

#[test]
fn extract_host_port_handles_multibyte_utf8_and_strips_query_and_fragment_secrets() {
    use super::settings::extract_host_port;

    // 1. Multi-byte UTF-8 spanning byte index 7 or 8 must never panic
    for non_ascii in [
        "abcdef🚀",
        "abcdeéfg",
        "123456é8",
        "日本語://192.168.100.1/A7K9M2P4",
        "http:🚀//192.168.100.1",
    ] {
        assert_eq!(extract_host_port(non_ascii), None);
    }

    // 2. Query / fragment URLs without '/' must strip secrets cleanly
    assert_eq!(
        extract_host_port("http://192.168.100.1:8790?token=SECRET"),
        Some("192.168.100.1:8790")
    );
    assert_eq!(
        extract_host_port("HTTP://192.168.100.1#secret-fragment"),
        Some("192.168.100.1")
    );
    assert_eq!(
        extract_host_port("Https://192.168.100.1:8443?k=1#f"),
        Some("192.168.100.1:8443")
    );
    assert_eq!(
        extract_host_port("Http://192.168.100.1/A7K9M2P4?t=SECRET"),
        Some("192.168.100.1")
    );
    assert_eq!(extract_host_port("http://?token=SECRET"), None);
    assert_eq!(extract_host_port("https://#frag"), None);

    // 3. End-to-end via KodoInput::DevWifiSetupUpdate: neither panics nor leaks token
    let mut eng = wake_engine();
    let t = open_wifi_and_updates(&mut eng, 2.0);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Waiting,
            url: StackStr::from_str_trunc("abcdef🚀123456"),
            ..DevWifiSetupUi::default()
        }),
        t + 0.04,
    );
    assert!(eng.dev_state().qr.host_port.is_empty());

    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Waiting,
            url: StackStr::from_str_trunc("http://192.168.100.1:8790?token=SECRET"),
            ..DevWifiSetupUi::default()
        }),
        t + 0.06,
    );
    assert_eq!(eng.dev_state().qr.host_port.as_str(), "192.168.100.1:8790");
    assert!(!eng.dev_state().qr.encode_failed);
}
