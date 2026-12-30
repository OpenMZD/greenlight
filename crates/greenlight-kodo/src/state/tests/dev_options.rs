//! Unit tests for Settings -> Developer Options 7-tap unlock, 5/6-row sub-page,
//! ADB-style SSH Key/CA approval modal & 60 s window, parked/driving/Reverse fail-closed
//! interlocks, QR Wi-Fi setup lifecycle, and daemon hydration.

use mzd_protocol::VehicleGear;

use super::*;
use crate::layout::{HIT_DEV_QR_ACTION, HIT_TOP_BACK_GROUP_TITLE};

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

fn sample_qr_waiting() -> DevWifiSetupUi {
    DevWifiSetupUi {
        phase: DevQrPhase::Waiting,
        url: StackStr::from_str_trunc("http://192.168.100.1:8790/?t=A7K9M2P4X3Q8"),
        ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        host_port: StackStr::new(),
        short_code: StackStr::from_str_trunc("A7K9-M2P4"),
        remaining_s: Some(300),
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
fn dev_options_subpage_rows_and_upload_hints() {
    let mut eng = wake_engine();
    let mut t = unlock_and_open_dev_options(&mut eng, 2.0);

    // NavStack hierarchy & layout metrics
    assert_eq!(eng.nav_stack().depth(), 3);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
    let layout = eng.settings_list_layout();
    assert_eq!(layout.row_top, 114.0);
    assert_eq!(layout.row_pitch, 70.0);

    // Unconfigured: 4 rows (Forget Home Wi-Fi hidden until configured)
    assert_eq!(eng.active_settings_rows().len(), 4);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Uploads from RAM at home · queues up to 5 drives away")
    );

    // Row 0: Auto-Upload Logs toggle emits SetDevAutoUploadLogs
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SetDevAutoUploadLogs { enabled: true }]
    );
    t += 0.1;

    // Row 1: Home Wi-Fi Setup shows "Not Configured  ›"
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(
        eng.active_settings_rows()[1].id,
        SettingRowId::DevHomeWifiSetup
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Configure home Wi-Fi and log upload URL via iPhone")
    );

    // Hydrate configured Home Wi-Fi (0 trusted SSH keys yet -> SSH Debug still connectable!)
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
            ssh_configured: false,
            trusted_ssh_count: 0,
            queued_drives: 3,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        }),
        t + 0.1,
    );
    assert_eq!(eng.active_settings_rows().len(), 5);
    assert_eq!(
        eng.active_settings_rows()[4].id,
        SettingRowId::DevForgetHomeWifi
    );

    // Row 2: Upload Logs Now live hints & footer across all upload states
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.2);
    assert_eq!(eng.frame().set_row_idx, 2);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("3 compressed drives queued · press to upload")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.25);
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
        t + 0.30,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.32);
    assert!(eng.drain_actions().next().is_none());

    eng.handle_input(
        KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
            state: DevUploadState::Uploaded,
            queued_drives: 0,
            last_upload_age: StackStr::from_str_trunc("2m ago"),
            detail: StackStr::new(),
        }),
        t + 0.35,
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Last uploaded 2m ago · press to upload RAM log")
    );
}

#[test]
fn dev_options_ssh_authorize_window_forget_confirm_and_header_back() {
    let mut eng = wake_engine();
    let mut t = unlock_and_open_dev_options(&mut eng, 2.0);
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
            ssh_configured: false,
            trusted_ssh_count: 0,
            queued_drives: 0,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
        }),
        t,
    );

    // Row 3: Live SSH Debug works even with 0 pre-configured keys -> inserts Row 4 Authorize SSH!
    eng.handle_input(KodoInput::CommanderRotate(3), t + 0.10);
    assert_eq!(eng.frame().set_row_idx, 3);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SetDevLiveSshDebug { enabled: true }]
    );
    eng.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.42"),
            error: StackStr::new(),
            auth_window_remaining_s: 0,
            trusted_ssh_count: Some(2),
        }),
        t + 0.15,
    );
    assert_eq!(eng.active_settings_rows().len(), 6);
    assert_eq!(
        eng.active_settings_rows()[4].id,
        SettingRowId::DevAuthorizeSsh
    );
    assert_eq!(
        eng.active_settings_rows()[5].id,
        SettingRowId::DevForgetHomeWifi
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("ssh root@198.51.100.42 · tap or drive to return to CarPlay AP")
    );

    // Row 4: Authorize New SSH Key opens 60 s window and ticks down cleanly
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.18);
    assert_eq!(eng.frame().set_row_idx, 4);
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Opens 60 s approval window · 2 trusted keys/CAs")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.20);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::OpenDevSshAuthWindow {
            duration_secs: DEV_SSH_AUTH_WINDOW_DEFAULT_SECS
        }]
    );
    assert_eq!(
        eng.dev_footer_whisper().as_deref(),
        Some("Connect via ssh root@198.51.100.42 now · 2 trusted keys/CAs")
    );
    if let SettingKind::Action { hint, .. } = eng.active_settings_rows()[4].kind {
        assert_eq!(hint.as_str(), "Open · 60s");
    } else {
        panic!("DevAuthorizeSsh must be SettingKind::Action");
    }
    t = step_frames(&mut eng, 121, 1.0 / 60.0, t + 0.25);
    if let SettingKind::Action { hint, .. } = eng.active_settings_rows()[4].kind {
        assert_eq!(hint.as_str(), "Open · 58s");
    }

    // Row 5: Forget Home Wi-Fi opens destructive crimson confirm defaulting to Cancel
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.05);
    assert_eq!(eng.frame().set_row_idx, 5);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    assert!(!eng.frame().confirm.focus_right);
    assert!(!ConfirmKind::ForgetHomeWifi.is_destructive_action(0));
    assert!(ConfirmKind::ForgetHomeWifi.is_destructive_action(1));

    // Confirm Forget -> emits ForgetDevHomeWifi, removes Authorize + Forget rows, clamps focus
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.12);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.15);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::ForgetDevHomeWifi]
    );
    assert_eq!(eng.active_settings_rows().len(), 4);
    assert_eq!(eng.frame().set_row_idx, 3);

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
            error: StackStr::new(),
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
    // Mismatched request_id dismissal is ignored
    eng.handle_input(
        KodoInput::DevSshAuthPromptDismissed { request_id: 999 },
        t + 0.30,
    );
    assert!(eng.frame().confirm.active.is_some());
    // Matching request_id dismisses without echoing RespondDevSshAuth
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
fn dev_qr_setup_lifecycle_saved_auto_return_and_cancel_paths() {
    let mut eng = wake_engine();
    let mut t = unlock_and_open_dev_options(&mut eng, 2.0);

    // Open QR setup from Row 1
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.05);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    assert_eq!(eng.nav_stack().depth(), 4);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StartDevWifiSetup]
    );

    // Receive live QR URL -> matrix encoded as V3 29x29 and host:port extracted
    eng.handle_input(KodoInput::DevWifiSetupUpdate(sample_qr_waiting()), t + 0.10);
    assert_eq!(eng.dev_state().qr.matrix.dim, 29);
    assert_eq!(eng.dev_state().qr.host_port.as_str(), "192.168.100.1:8790");
    assert_eq!(eng.dev_state().qr.ap_ssid.as_str(), "Mazda-Greenlight-8F3A");

    // Touch tap on Cancel action closes cleanly with single StopDevWifiSetup
    let cx = 0.5 * (HIT_DEV_QR_ACTION.x0 + HIT_DEV_QR_ACTION.x1);
    let cy = 0.5 * (HIT_DEV_QR_ACTION.y0 + HIT_DEV_QR_ACTION.y1);
    tap_at(&mut eng, cx, cy, t + 0.20, t + 0.25);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StopDevWifiSetup]
    );

    // Stale Waiting packet after Cancel is ignored (phase remains Inactive)
    eng.handle_input(KodoInput::DevWifiSetupUpdate(sample_qr_waiting()), t + 0.30);
    assert_eq!(eng.dev_state().qr.phase, DevQrPhase::Inactive);

    // Re-open, receive Saved -> updates configured_ssid/ssh_configured, holds 1.6 s, auto-returns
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
    assert!(eng.dev_state().ssh_configured);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);

    // Advance 1.7 s -> auto-returns to SettingsDeveloper with single StopDevWifiSetup
    t = step_frames(&mut eng, 105, 1.0 / 60.0, t + 0.50);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StopDevWifiSetup]
    );

    // Re-open and let 300 s timeout expire (stepping at 35 ms max per-frame clamp)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    let _ = eng.drain_actions().count();
    let _ = step_frames(&mut eng, 8_600, 0.035, t + 0.15);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
    assert_eq!(notice_str(&eng), "Wi-Fi setup timed out");
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::StopDevWifiSetup]
    );
}

#[test]
fn dev_qr_and_ssh_fail_closed_on_driving_reverse_sleep_and_departure() {
    let mut eng = wake_engine();
    let t = unlock_and_open_dev_options(&mut eng, 2.0);

    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_upload_logs: false,
            configured_ssid: StackStr::from_str_trunc("HomeNet"),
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
            error: StackStr::new(),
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
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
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

    // While unparked, rows 1/2/3/Authorize show "Park Required" and block activation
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
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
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
            error: StackStr::new(),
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

    // Exiting Reverse returns to SettingsDeveloper (never back to closed QR screen)
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.50);
    assert_eq!(eng.screen, Screen::Settings);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);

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

    // Re-enter Developer Options + QR then ACC sleep -> tears down QR cleanly
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.65);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.70);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);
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
fn dev_sync_snapshot_disabling_dev_mode_closes_open_subpages_and_confirm() {
    let mut eng = wake_engine();
    let t = unlock_and_open_dev_options(&mut eng, 2.0);
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
            ssh_configured: true,
            trusted_ssh_count: 1,
            queued_drives: 1,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight"),
        }),
        t,
    );
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.05);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );

    // Daemon snapshot turns developer_mode off -> closes modal + Developer Options cleanly
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: false,
            ..DevSyncConfigUi::default()
        }),
        t + 0.12,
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
}

#[test]
fn dev_footer_tap_never_triggers_culled_forget_row_and_countdown_preserves_scroll() {
    let mut eng = wake_engine();
    let mut t = unlock_and_open_dev_options(&mut eng, 2.0);
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet"),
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
            ip_addr: StackStr::from_str_trunc("198.51.100.42"),
            error: StackStr::new(),
            auth_window_remaining_s: 60,
            trusted_ssh_count: Some(1),
        }),
        t + 0.05,
    );
    assert_eq!(eng.active_settings_rows().len(), 6);
    assert_eq!(eng.frame().set_row_idx, 0);
    t = step_frames(&mut eng, 10, 1.0 / 60.0, t + 0.10);

    // P1-2: At scroll=0, Row 5 (Forget Home Wi-Fi) is culled at y=464 below feather_bot_end=436.
    // Tapping the contextual footer whisper at (400, 448) or feather edge (400, 438) MUST NOT open ForgetHomeWifi!
    tap_at(&mut eng, 400.0, 448.0, t + 0.02, t + 0.06);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().set_row_idx, 0);
    tap_at(&mut eng, 400.0, 438.0, t + 0.10, t + 0.14);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().set_row_idx, 0);

    // P2-1: Drag-scrolling the 6-row list down while focused on Row 0 must NOT snap back
    // when the 1 Hz `Open · 60s -> 59s` countdown ticks!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 360.0,
        },
        t + 0.20,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 400.0,
            y: 290.0,
        },
        t + 0.24,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 290.0,
        },
        t + 0.26,
    );
    t = step_frames(&mut eng, 5, 1.0 / 60.0, t + 0.28);
    let scroll_before_tick = eng.frame().set_scroll_y;
    assert!(
        scroll_before_tick > 40.0,
        "Touch swipe must scroll 6-row list down, got {scroll_before_tick}"
    );
    // Step 1.1 s across the 60s -> 59s 1 Hz countdown tick
    t = step_frames(&mut eng, 66, 1.0 / 60.0, t);
    if let SettingKind::Action { hint, .. } = eng.active_settings_rows()[4].kind {
        assert_eq!(hint.as_str(), "Open · 59s");
    } else {
        panic!("DevAuthorizeSsh must remain SettingKind::Action");
    }
    assert!(
        eng.frame().set_scroll_y > 40.0,
        "1 Hz SSH countdown tick must preserve scrolled position instead of snapping back to row 0 (got {})",
        eng.frame().set_scroll_y
    );

    // Once scrolled down so Row 5 is visible inside the pane (y ~ 394 <= 428), tapping it opens ForgetHomeWifi!
    tap_at(&mut eng, 400.0, 394.0, t + 0.02, t + 0.06);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
}

#[test]
fn dev_forget_confirm_dismisses_on_departure_category_focus_and_clear_and_oversized_qr_clears_matrix()
 {
    let mut eng = wake_engine();
    let t = unlock_and_open_dev_options(&mut eng, 2.0);
    let configured = DevSyncConfigUi {
        developer_mode: true,
        auto_upload_logs: true,
        configured_ssid: StackStr::from_str_trunc("GarageNet"),
        ssh_configured: true,
        trusted_ssh_count: 1,
        queued_drives: 0,
        ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight"),
    };
    eng.handle_input(KodoInput::DevSyncConfigSnapshot(configured), t);

    // 1. Leaving Settings dismisses ForgetHomeWifi
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.05);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.12);
    assert!(eng.frame().confirm.active.is_none());

    // 2. FocusSettingsCategory dismisses ForgetHomeWifi
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.20);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.22); // open Developer Options
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.24);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.26);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Audio),
        t + 0.30,
    );
    assert!(eng.frame().confirm.active.is_none());

    // 3. DevSyncConfigSnapshot clearing configured_ssid dismisses ForgetHomeWifi
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t + 0.35,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.37);
    let dev_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions present");
    eng.handle_input(KodoInput::CommanderRotate(dev_idx as i8), t + 0.39);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.41);
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.43);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.45);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            configured_ssid: StackStr::new(),
            ..configured
        }),
        t + 0.48,
    );
    assert!(eng.frame().confirm.active.is_none());

    // 4. Nit: Over-capacity (>62 B) URL clears any previously encoded QR matrix instead of leaving stale QR
    eng.handle_input(KodoInput::CommanderRotate(-2), t + 0.52); // Row 1 Home Wi-Fi Setup
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.54);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDevWifiQr);
    eng.handle_input(KodoInput::DevWifiSetupUpdate(sample_qr_waiting()), t + 0.56);
    assert_eq!(eng.dev_state().qr.matrix.dim, 29);
    eng.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Waiting,
            url: StackStr::from_str_trunc(
                "http://192.168.100.1:8790/?t=0123456789abcdefghijklmnopqrstuvwxyzABC",
            ),
            ..DevWifiSetupUi::default()
        }),
        t + 0.58,
    );
    assert_eq!(
        eng.dev_state().qr.matrix.dim,
        0,
        "Over-capacity >62 B URL must clear stale QR matrix"
    );
}
