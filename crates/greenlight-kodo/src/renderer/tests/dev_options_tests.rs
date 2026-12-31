//! GC2000 renderer budget, Zero-Box Smooth Liquid QR + Mazda Flying-M vertex-budget,
//! Wi-Fi & Updates / Developer Options IA, ADB SSH approval modal, Home Stop 0 SSH IP hint,
//! and zero-VBO-growth tests.

use super::{Gc2000TestHarness, assert_gc2000_frame_budget, mock_gl};
use crate::qr::QrEcLevel;
use crate::renderer::vbo_ring::INIT_PRIMARY_RIBBON_VBO_VERTS;
use crate::state::{
    ConfirmKind, DevLiveSshState, DevLiveSshUi, DevQrPhase, DevSyncConfigUi, DevUploadState,
    DevUploadStatusUi, DevWifiSetupUi, HardKey, KodoInput, ManualUploadTransport, NavRoute,
    PairedDeviceUi, Screen, SettingCategoryId, SettingRowId, StackStr,
};

fn open_wifi_and_updates_in_harness(h: &mut Gc2000TestHarness, dev_mode: bool) {
    h.step_only(75);
    h.engine.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: dev_mode,
            auto_download_updates: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet-5G"),
            saved_network_count: 2,
            ssh_configured: true,
            trusted_ssh_count: 2,
            queued_drives: 2,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            manual_upload_transport: ManualUploadTransport::CompanionRelayOnly,
        }),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    assert_eq!(
        h.engine.active_settings_rows()[0].id,
        SettingRowId::SystemWifiAndUpdates
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.nav_stack().top(), NavRoute::SettingsWifi);
    h.warm_all();
    h.step_render(30);
}

fn open_dev_options_in_harness(h: &mut Gc2000TestHarness) {
    h.step_only(75);
    h.engine.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_download_updates: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet-5G"),
            saved_network_count: 2,
            ssh_configured: true,
            trusted_ssh_count: 2,
            queued_drives: 2,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            manual_upload_transport: ManualUploadTransport::CompanionRelayOnly,
        }),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    let dev_idx = h
        .engine
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions present");
    if dev_idx > 0 {
        h.engine
            .handle_input(KodoInput::CommanderRotate(dev_idx as i8), h.now);
    }
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.nav_stack().top(), NavRoute::SettingsDeveloper);
    h.warm_all();
    h.step_render(30);
}

#[test]
fn wifi_and_updates_subpage_and_forget_confirm_meet_gc2000_budget_with_zero_vbo_growth() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    open_wifi_and_updates_in_harness(&mut h, false);

    assert_eq!(h.engine.active_settings_rows().len(), 5);
    h.step_render_budget(6, "wifi-updates-row0");

    // Step focus across all 5 zero-scroll rows and assert GC2000 budget + 0 VBO growth
    for row in 1..5 {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        assert_eq!(h.engine.frame().set_row_idx, row);
        h.step_render_budget(4, "wifi-updates-row");
        h.step_assert_zero_vbo_grow("wifi-updates-row", 3);
        let st = h.renderer.last_stats();
        assert!(st.ribbon_verts > 0 && st.text_verts > 120);
    }

    // Open ConfirmKind::ForgetHomeWifi from Row 4 (Cancel focus then destructive Forget focus)
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(
        h.engine.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    h.step_render_budget(12, "forget-saved-wifi-cancel");
    h.step_assert_zero_vbo_grow("forget-saved-wifi-cancel", 4);

    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    assert!(h.engine.frame().confirm.focus_right);
    h.step_render_budget(12, "forget-saved-wifi-confirm");
    h.step_assert_zero_vbo_grow("forget-saved-wifi-confirm", 4);
}

#[test]
fn dev_options_three_row_subpage_meets_gc2000_budget_with_zero_vbo_growth() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    open_dev_options_in_harness(&mut h);

    // 1. SSH Off: 3 rows with dimmed "Enable SSH first" badge on Row 1
    assert_eq!(h.engine.active_settings_rows().len(), 3);
    h.step_render_budget(6, "dev-options-ssh-off");
    h.step_assert_zero_vbo_grow("dev-options-ssh-off", 3);

    // 2. SSH Active + open 48 s Authorize window + Uploaded status across all 3 rows
    h.engine.handle_input(
        KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
            state: DevUploadState::Uploaded,
            queued_drives: 0,
            last_upload_age: StackStr::from_str_trunc("4m ago"),
            detail: StackStr::new(),
        }),
        h.now,
    );
    h.engine.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.42"),
            reachable_ips: StackStr::from_str_trunc("198.51.100.42 · 192.168.100.1"),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 48,
            trusted_ssh_count: Some(2),
        }),
        h.now,
    );
    assert_eq!(h.engine.active_settings_rows().len(), 3);
    for row in 0..3 {
        if row > 0 {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        }
        assert_eq!(h.engine.frame().set_row_idx, row);
        h.step_render_budget(4, "dev-options-ssh-active");
        h.step_assert_zero_vbo_grow("dev-options-ssh-active", 3);
        let st = h.renderer.last_stats();
        assert!(st.ribbon_verts > 0 && st.text_verts > 120);
    }
}

#[test]
fn dev_adb_ssh_approval_modals_and_home_wifi_hint_meet_gc2000_budget() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.step_only(75);
    h.warm_all();
    h.step_render(15);

    // Activate Home Wi-Fi SSH Debug -> Home Stop 0 shows "Home Wi-Fi · 198.51.100.42"
    h.engine.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.42"),
            reachable_ips: StackStr::from_str_trunc("198.51.100.42"),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 60,
            trusted_ssh_count: Some(1),
        }),
        h.now,
    );
    h.step_render_budget(6, "home-stop0-ssh-no-phones");
    h.step_assert_zero_vbo_grow("home-stop0-ssh-no-phones", 4);

    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    h.step_render_budget(6, "home-stop0-ssh-paired-phone");
    h.step_assert_zero_vbo_grow("home-stop0-ssh-paired-phone", 4);

    // Regular Ed25519 SSH approval modal across all 3 stops
    h.engine.handle_input(
        KodoInput::DevSshAuthPrompt {
            request_id: 1,
            is_ca_cert: false,
            key_type: StackStr::from_str_trunc("ssh-ed25519"),
            fingerprint: StackStr::from_str_trunc(
                "SHA256:xY9kLmNoPqRsTuVwXyZ0123456789AbCdEfGhIjKlMn",
            ),
            principal_hint: StackStr::from_str_trunc("macbook"),
        },
        h.now,
    );
    assert!(matches!(
        h.engine.frame().confirm.active,
        Some(ConfirmKind::ApproveSshKey(_))
    ));
    for idx in 0..3u8 {
        if idx > 0 {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        }
        assert_eq!(h.engine.frame().confirm.focus_idx, idx);
        h.step_render_budget(8, "ssh-approve-key");
        h.step_assert_zero_vbo_grow("ssh-approve-key", 3);
    }

    // OpenSSH CA certificate approval modal across all 3 stops
    h.engine.handle_input(
        KodoInput::DevSshAuthPrompt {
            request_id: 2,
            is_ca_cert: true,
            key_type: StackStr::from_str_trunc("ssh-ed25519-cert-v01"),
            fingerprint: StackStr::from_str_trunc(
                "SHA256:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789xY9kLmN",
            ),
            principal_hint: StackStr::from_str_trunc("root@home-ca"),
        },
        h.now,
    );
    for idx in 0..3u8 {
        if idx > 0 {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        }
        assert_eq!(h.engine.frame().confirm.focus_idx, idx);
        h.step_render_budget(8, "ssh-approve-ca");
        h.step_assert_zero_vbo_grow("ssh-approve-ca", 3);
    }
}

#[test]
fn smooth_liquid_inverted_qr_v2q_v3h_and_v4m_stay_under_vbo_budget_across_all_phases() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    open_wifi_and_updates_in_harness(&mut h, false);

    // Open SettingsDevWifiQr from Wi-Fi & Updates Row 1
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.nav_stack().top(), NavRoute::SettingsDevWifiQr);

    // 1. Empty matrix ("Preparing QR…") renders cleanly within budget
    h.step_render_budget(8, "qr-preparing");

    // 2. Default compact V2-Q (25x25) mDNS URL with 32% OEM Mazda Flying-M crest + IP fallback line
    h.engine.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Waiting,
            url: StackStr::from_str_trunc("HTTP://GREENLIGHT.LOCAL"),
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            host_port: StackStr::from_str_trunc("greenlight.local"),
            saved_ssid: StackStr::new(),
            ssh_configured: false,
            error: StackStr::new(),
        }),
        h.now,
    );
    assert_eq!(h.engine.dev_state().qr.matrix.dim, 25);
    assert_eq!(h.engine.dev_state().qr.matrix.ec_level, QrEcLevel::Q);
    h.step_render_budget(6, "qr-v2q-mdns-waiting");
    let v2q_stats = h.renderer.last_stats();
    assert_gc2000_frame_budget("qr-v2q-mdns-waiting", v2q_stats);
    assert!(
        v2q_stats.ribbon_verts <= INIT_PRIMARY_RIBBON_VBO_VERTS,
        "Smooth Liquid V2-Q QR must fit INIT_PRIMARY_RIBBON_VBO_VERTS ({INIT_PRIMARY_RIBBON_VBO_VERTS}), got {}",
        v2q_stats.ribbon_verts
    );
    assert!(v2q_stats.text_verts > 120);
    h.step_assert_zero_vbo_grow("qr-v2q-mdns-steady", 6);

    // 2b. Direct IP fallback V2-Q (25x25) also renders within budget
    h.engine.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Waiting,
            url: StackStr::from_str_trunc("HTTP://192.168.100.1"),
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            host_port: StackStr::new(),
            saved_ssid: StackStr::new(),
            ssh_configured: false,
            error: StackStr::new(),
        }),
        h.now,
    );
    assert_eq!(h.engine.dev_state().qr.matrix.dim, 25);
    assert_eq!(h.engine.dev_state().qr.matrix.ec_level, QrEcLevel::Q);
    h.step_render_budget(4, "qr-v2q-ip-waiting");

    // 3. V3-H (29x29, 30% max ECC) with 34% OEM Mazda Flying-M crest + non-CarPlay Step 1 copy
    h.engine
        .handle_input(KodoInput::CarPlayConnected(false), h.now);
    h.engine.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::PageOpened,
            url: StackStr::from_str_trunc("HTTP://192.168.100.1:8790/COMPANION"),
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            host_port: StackStr::new(),
            saved_ssid: StackStr::new(),
            ssh_configured: false,
            error: StackStr::new(),
        }),
        h.now,
    );
    assert_eq!(h.engine.dev_state().qr.matrix.dim, 29);
    assert_eq!(h.engine.dev_state().qr.matrix.ec_level, QrEcLevel::H);
    h.step_render_budget(6, "qr-v3h-connected");
    let v3h_stats = h.renderer.last_stats();
    assert!(
        v3h_stats.ribbon_verts <= INIT_PRIMARY_RIBBON_VBO_VERTS,
        "Smooth Liquid V3-H QR must fit INIT_PRIMARY_RIBBON_VBO_VERTS ({INIT_PRIMARY_RIBBON_VBO_VERTS}), got {}",
        v3h_stats.ribbon_verts
    );
    h.step_assert_zero_vbo_grow("qr-v3h-steady", 6);

    // 4. Dense V4-M (33x33) byte-mode fallback across Failed and Saved phases
    let v4_url = "http://192.168.100.1:8790/?t=A7K9M2P4X3Q8Z9W1B2C3";
    for (phase, saved_ssid, err) in [
        (DevQrPhase::Failed, "", "Home Wi-Fi auth failed"),
        (DevQrPhase::Saved, "GarageNet-5G", ""),
    ] {
        h.engine.handle_input(
            KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                phase,
                url: StackStr::from_str_trunc(v4_url),
                ap_ssid: StackStr::from_str_trunc("Mazda Greenlight Wi-Fi"),
                host_port: StackStr::new(),
                saved_ssid: StackStr::from_str_trunc(saved_ssid),
                ssh_configured: true,
                error: StackStr::from_str_trunc(err),
            }),
            h.now,
        );
        assert_eq!(h.engine.dev_state().qr.matrix.dim, 33);
        assert_eq!(h.engine.dev_state().qr.matrix.ec_level, QrEcLevel::M);
        h.step_render_budget(4, "qr-v4m-phase");
        let st = h.renderer.last_stats();
        assert!(
            st.ribbon_verts <= INIT_PRIMARY_RIBBON_VBO_VERTS,
            "Smooth Liquid V4-M fallback QR must fit INIT_PRIMARY_RIBBON_VBO_VERTS ({INIT_PRIMARY_RIBBON_VBO_VERTS}), got {}",
            st.ribbon_verts
        );
        h.step_assert_zero_vbo_grow("qr-v4m-phase", 3);
    }
}

#[test]
fn ssh_auth_titles_fingerprints_and_forget_detail_never_truncate_in_real_msdf_metrics() {
    use crate::msdf::{FontWeight, MsdfAtlas, TextBatcher};
    use crate::renderer::overlays::{
        FORGET_HOME_WIFI_DETAIL, SSH_AUTH_LEFT_MAX_W, fit_ssh_auth_title_px,
        split_fingerprint_lines,
    };
    use crate::tokens::{FONT_ACTION, FONT_BODY, FONT_CONFIRM_TITLE, FONT_MICRO};

    let text = TextBatcher::new(MsdfAtlas::builtin(), 256);

    // 1. Both SSH approval titles fit completely inside SSH_AUTH_LEFT_MAX_W (336 px)
    for title in ["Allow SSH Access?", "Allow SSH Certificate?"] {
        let px = fit_ssh_auth_title_px(&text, title, SSH_AUTH_LEFT_MAX_W);
        assert!(
            (FONT_ACTION..=FONT_CONFIRM_TITLE).contains(&px),
            "Title '{title}' fitted size {px} out of range"
        );
        let w = text.measure_width(title, FontWeight::Medium, px);
        assert!(
            w <= SSH_AUTH_LEFT_MAX_W,
            "Title '{title}' width {w:.1} px exceeds {SSH_AUTH_LEFT_MAX_W:.1} px at {px} px"
        );
    }

    // 2. Realistic AND worst-case wide 50-char OpenSSH SHA256 fingerprints wrap cleanly
    for fp in [
        "SHA256:xY9kLmNoPqRsTuVwXyZ0123456789AbCdEfGhIjKlMn",
        "SHA256:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789xY9kLmN",
        "SHA256:WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW",
    ] {
        let lines = split_fingerprint_lines(&text, fp, SSH_AUTH_LEFT_MAX_W);
        let joined: String = lines.iter().copied().collect();
        assert_eq!(joined, fp, "Fingerprint characters must not be lost");
        for (i, line) in lines.iter().enumerate() {
            let w = text.measure_width(line, FontWeight::Regular, FONT_MICRO);
            assert!(
                w <= SSH_AUTH_LEFT_MAX_W,
                "Fingerprint '{fp}' line {i} ('{line}') width {w:.1} px exceeds {SSH_AUTH_LEFT_MAX_W:.1} px"
            );
        }
    }

    // 3. ForgetHomeWifi detail wraps cleanly within 2 lines at SSH_AUTH_LEFT_MAX_W (336 px)
    let mut line_count = 1usize;
    let mut cur = String::new();
    for word in FORGET_HOME_WIFI_DETAIL.split_whitespace() {
        let candidate = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if text.measure_width(&candidate, FontWeight::Regular, FONT_MICRO) <= SSH_AUTH_LEFT_MAX_W {
            cur = candidate;
        } else {
            line_count += 1;
            cur = word.to_string();
            assert!(
                text.measure_width(&cur, FontWeight::Regular, FONT_MICRO) <= SSH_AUTH_LEFT_MAX_W
            );
        }
    }
    assert!(
        line_count <= 2,
        "FORGET_HOME_WIFI_DETAIL must fit in <= 2 lines at {SSH_AUTH_LEFT_MAX_W} px, took {line_count}"
    );

    // 4. QR right-stage instructions fit cleanly on single lines within QR_RIGHT_STEP_MAX_W (346 px)
    // staying flush inside QR_RIGHT_EDGE_X (756 px)
    use crate::renderer::settings::dev_qr::{QR_RIGHT_EDGE_X, QR_RIGHT_STEP_MAX_W};
    assert_eq!(QR_RIGHT_EDGE_X, 756.0);
    assert_eq!(QR_RIGHT_STEP_MAX_W, 346.0);
    for step_copy in ["Keep iPhone on CarPlay Wi-Fi", "Scan QR code with Camera"] {
        let w = text.measure_width(step_copy, FontWeight::Regular, FONT_BODY);
        assert!(
            w <= QR_RIGHT_STEP_MAX_W,
            "QR step copy '{step_copy}' width {w:.1} px exceeds {QR_RIGHT_STEP_MAX_W:.1} px"
        );
    }
}

#[test]
fn all_wifi_and_developer_footer_whispers_fit_700px_msdf_budget_without_truncation() {
    use crate::msdf::{FontWeight, MsdfAtlas, TextBatcher};
    use crate::renderer::settings::dev_qr::DEV_FOOTER_MAX_W;
    use crate::state::KodoEngine;
    use crate::tokens::FONT_MICRO;

    let text = TextBatcher::new(MsdfAtlas::builtin(), 256);
    let assert_fits = |label: &str, whisper: &str| {
        let w = text.measure_width(whisper, FontWeight::Regular, FONT_MICRO);
        assert!(
            w <= DEV_FOOTER_MAX_W,
            "Footer whisper [{label}] '{whisper}' width {w:.1} px exceeds {DEV_FOOTER_MAX_W:.1} px"
        );
    };

    let mut eng = KodoEngine::new();
    let t = 2.0;
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_download_updates: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet-5G"),
            saved_network_count: 5,
            ssh_configured: true,
            trusted_ssh_count: 99,
            queued_drives: 99,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            manual_upload_transport: ManualUploadTransport::DedicatedSecondaryWifi,
        }),
        t,
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t);

    // 1. All 5 NavRoute::SettingsWifi rows
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsWifi);
    assert_eq!(eng.active_settings_rows().len(), 5);
    for row in 0..5 {
        if row > 0 {
            eng.handle_input(KodoInput::CommanderRotate(1), t);
        }
        let w = eng.dev_footer_whisper().expect("SettingsWifi whisper");
        assert_fits(&format!("SettingsWifi row {row}"), w.as_str());
    }

    // 2. All NavRoute::SettingsDeveloper static + worst-case dynamic states
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);
    let dev_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions present");
    eng.handle_input(KodoInput::CommanderRotate(dev_idx as i8), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.nav_stack().top(), NavRoute::SettingsDeveloper);

    // Row 0: Home Wi-Fi SSH Debug (Off, Connecting, Active, Failed)
    let ssh_cases = [
        (DevLiveSshState::Off, "", "", 0u16),
        (DevLiveSshState::Connecting, "", "", 0),
        (DevLiveSshState::Active, "", "", 0),
        (DevLiveSshState::Active, "192.168.100.255", "", 0),
        (DevLiveSshState::Failed, "", "", 0),
    ];
    for (st, ip, ips, win) in ssh_cases {
        eng.handle_input(
            KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                state: st,
                ip_addr: StackStr::from_str_trunc(ip),
                reachable_ips: StackStr::from_str_trunc(ips),
                error: StackStr::new(),
                ssh_auth_error: StackStr::new(),
                auth_window_remaining_s: win,
                trusted_ssh_count: Some(99),
            }),
            t,
        );
        let w = eng.dev_footer_whisper().expect("DevLiveSshDebug whisper");
        assert_fits(&format!("SSH {st:?} ip={ip} ips={ips}"), w.as_str());
    }

    // Row 1: Authorize New SSH Key (0/1/99 keys, closed/open)
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    let auth_cases = [
        (DevLiveSshState::Off, "", 0u16, 0u16),
        (DevLiveSshState::Active, "192.168.100.255", 0, 1),
        (DevLiveSshState::Active, "192.168.100.255", 0, 99),
        (DevLiveSshState::Active, "", 60, 99),
        (DevLiveSshState::Active, "192.168.100.255", 60, 99),
    ];
    for (st, ip, win, count) in auth_cases {
        eng.handle_input(
            KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                state: st,
                ip_addr: StackStr::from_str_trunc(ip),
                reachable_ips: StackStr::new(),
                error: StackStr::new(),
                ssh_auth_error: StackStr::new(),
                auth_window_remaining_s: win,
                trusted_ssh_count: Some(count),
            }),
            t,
        );
        let w = eng.dev_footer_whisper().expect("DevAuthorizeSsh whisper");
        assert_fits(
            &format!("AuthSSH win={win} cnt={count} ip={ip}"),
            w.as_str(),
        );
    }

    // Row 2: Upload Diagnostics Now (Idle 0/1/99, Connecting, Uploading, Uploaded with age, Uploaded no age, Failed)
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    let upload_cases = [
        (DevUploadState::Idle, 0u8, ""),
        (DevUploadState::Idle, 1, ""),
        (DevUploadState::Idle, 99, ""),
        (DevUploadState::Connecting, 99, ""),
        (DevUploadState::Uploading, 99, ""),
        (DevUploadState::Uploaded, 0, "59m ago"),
        (DevUploadState::Uploaded, 0, ""),
        (DevUploadState::Failed, 0, ""),
    ];
    for (st, queued, age) in upload_cases {
        eng.handle_input(
            KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                state: st,
                queued_drives: queued,
                last_upload_age: StackStr::from_str_trunc(age),
                detail: StackStr::new(),
            }),
            t,
        );
        let w = eng.dev_footer_whisper().expect("DevUploadLogsNow whisper");
        assert_fits(&format!("Upload {st:?} q={queued} age={age}"), w.as_str());
    }

    // Unconfigured SSH Off whisper
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            ..DevSyncConfigUi::default()
        }),
        t,
    );
    eng.handle_input(KodoInput::CommanderRotate(-2), t);
    let w = eng.dev_footer_whisper().expect("SSH Off unconfigured");
    assert_fits("SSH Off unconfigured", w.as_str());
}

#[test]
fn single_radio_upload_whispers_fit_700px_msdf_budget() {
    use crate::msdf::{FontWeight, MsdfAtlas, TextBatcher};
    use crate::renderer::settings::dev_qr::DEV_FOOTER_MAX_W;
    use crate::state::KodoEngine;
    use crate::tokens::FONT_MICRO;

    let text = TextBatcher::new(MsdfAtlas::builtin(), 256);
    let mut eng = KodoEngine::new();
    let t = 2.0;
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            manual_upload_transport: ManualUploadTransport::CompanionRelayOnly,
            ..DevSyncConfigUi::default()
        }),
        t,
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t);
    let dev_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions");
    eng.handle_input(KodoInput::CommanderRotate(dev_idx as i8), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    eng.handle_input(KodoInput::CommanderRotate(2), t);

    for queued in [0u8, 1, 99] {
        eng.handle_input(
            KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
                developer_mode: true,
                queued_drives: queued,
                manual_upload_transport: ManualUploadTransport::CompanionRelayOnly,
                ..DevSyncConfigUi::default()
            }),
            t,
        );
        let w = eng.dev_footer_whisper().expect("single-radio whisper");
        let px = text.measure_width(w.as_str(), FontWeight::Regular, FONT_MICRO);
        assert!(
            px <= DEV_FOOTER_MAX_W,
            "single-radio upload whisper q={queued} {:?} measured {px:.1}px > {DEV_FOOTER_MAX_W:.1}px",
            w.as_str()
        );
    }
}

#[test]
fn standing_ssh_dual_ip_footer_whispers_fit_700px_msdf_budget() {
    use crate::msdf::{FontWeight, MsdfAtlas, TextBatcher};
    use crate::renderer::settings::dev_qr::DEV_FOOTER_MAX_W;
    use crate::state::KodoEngine;
    use crate::tokens::FONT_MICRO;

    let text = TextBatcher::new(MsdfAtlas::builtin(), 256);
    let mut eng = KodoEngine::new();
    let t = 2.0;
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            trusted_ssh_count: 99,
            ssh_configured: true,
            ..DevSyncConfigUi::default()
        }),
        t,
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t);
    let dev_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions");
    eng.handle_input(KodoInput::CommanderRotate(dev_idx as i8), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);

    let dual = "192.168.100.255 · 192.168.100.255";
    for (row_delta, win, cnt) in [(0i8, 0u16, 99u16), (1, 0, 0), (0, 0, 99), (0, 60, 99)] {
        if row_delta != 0 {
            eng.handle_input(KodoInput::CommanderRotate(row_delta), t);
        }
        eng.handle_input(
            KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                state: DevLiveSshState::Off,
                ip_addr: StackStr::new(),
                reachable_ips: StackStr::from_str_trunc(dual),
                error: StackStr::new(),
                ssh_auth_error: StackStr::new(),
                auth_window_remaining_s: win,
                trusted_ssh_count: Some(cnt),
            }),
            t,
        );
        let w = eng.dev_footer_whisper().expect("standing SSH whisper");
        let px = text.measure_width(w.as_str(), FontWeight::Regular, FONT_MICRO);
        assert!(
            px <= DEV_FOOTER_MAX_W,
            "Standing SSH whisper '{}' width {px:.1} px exceeds {DEV_FOOTER_MAX_W:.1} px",
            w.as_str()
        );
    }
    // Also verify configured Wi-Fi + dual 15-char IPv4 on Row 0
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            saved_network_count: 1,
            trusted_ssh_count: 99,
            ssh_configured: true,
            ..DevSyncConfigUi::default()
        }),
        t,
    );
    eng.handle_input(KodoInput::CommanderRotate(-1), t);
    let w = eng.dev_footer_whisper().expect("configured standing SSH");
    let px = text.measure_width(w.as_str(), FontWeight::Regular, FONT_MICRO);
    assert!(
        px <= DEV_FOOTER_MAX_W,
        "Configured standing SSH whisper '{}' width {px:.1} px exceeds {DEV_FOOTER_MAX_W:.1} px",
        w.as_str()
    );
}

#[test]
fn qr_left_stage_placeholder_reflects_waiting_failed_encode_error_and_saved() {
    use crate::renderer::settings::dev_qr::qr_empty_placeholder;
    use crate::state::DevQrSessionState;

    let mut qr = DevQrSessionState {
        phase: DevQrPhase::Waiting,
        session_active: true,
        ..DevQrSessionState::default()
    };
    assert_eq!(qr_empty_placeholder(&qr), "Preparing QR…");

    qr.encode_failed = true;
    assert_eq!(qr_empty_placeholder(&qr), "QR unavailable");

    qr.phase = DevQrPhase::Failed;
    assert_eq!(qr_empty_placeholder(&qr), "Setup failed");

    qr.encode_failed = false;
    assert_eq!(qr_empty_placeholder(&qr), "Setup failed");

    qr.phase = DevQrPhase::Saved;
    assert_eq!(qr_empty_placeholder(&qr), "Wi-Fi saved");
}

#[test]
fn mazda_flying_m_crest_ear_clips_exact_oem_silhouette_with_zero_hole_fill() {
    use crate::renderer::geometry::RibbonBatcher;
    use crate::renderer::settings::qr_art::push_mazda_flying_m_crest;

    let mut ribbons = RibbonBatcher::new(2_048);
    let (cx, cy, rx) = (184.0f32, 232.0f32, 26.56f32);
    push_mazda_flying_m_crest(&mut ribbons, cx, cy, rx, [0.95, 0.97, 0.99, 1.0]);
    let verts = ribbons.vertices();
    assert_eq!(verts.len() % 3, 0);
    // 52 points per half -> 50 triangles per half -> 300 vertices total (zero fallback loss)
    assert_eq!(
        verts.len(),
        300,
        "Expected exact 2x50 ear-clipped triangles (300 verts), got {}",
        verts.len()
    );

    // Point-in-mesh hit counter across all emitted triangles (must be 1 inside metal, 0 in holes!)
    let s = rx / 0.728;
    let hits_at_sdf = |nx: f32, ny: f32| -> usize {
        let px = cx + nx * s;
        let py = cy - ny * s;
        let mut hits = 0usize;
        for base in (0..verts.len()).step_by(3) {
            let (ax, ay) = (verts[base].x, verts[base].y);
            let (bx, by) = (verts[base + 1].x, verts[base + 1].y);
            let (cx_, cy_) = (verts[base + 2].x, verts[base + 2].y);
            let c1 = (bx - ax) * (py - ay) - (by - ay) * (px - ax);
            let c2 = (cx_ - bx) * (py - by) - (cy_ - by) * (px - bx);
            let c3 = (ax - cx_) * (py - cy_) - (ay - cy_) * (px - cx_);
            if (c1 >= 0.0 && c2 >= 0.0 && c3 >= 0.0) || (c1 <= 0.0 && c2 <= 0.0 && c3 <= 0.0) {
                hits += 1;
            }
        }
        hits
    };

    // Metal interior points: top rim, bottom rim, center V join, left/right outer shield walls, wings
    for (nx, ny) in [
        (0.02, 0.53),
        (-0.02, 0.53),
        (0.02, -0.53),
        (-0.02, -0.53),
        (0.02, -0.18),
        (-0.02, -0.18),
        (0.67, 0.12),
        (-0.67, 0.12),
        (0.32, 0.23),
        (-0.32, 0.23),
    ] {
        assert_eq!(
            hits_at_sdf(nx, ny),
            1,
            "Metal point ({nx}, {ny}) must be covered by exactly 1 triangle (zero gap, zero overdraw)"
        );
    }

    // Cutout hole points: upper gull-wing V-bowl, lower left/right horseshoe voids, exterior
    for (nx, ny) in [
        (0.05, 0.30),
        (-0.05, 0.30),
        (0.35, -0.20),
        (-0.35, -0.20),
        (0.05, -0.38),
        (-0.05, -0.38),
        (0.80, 0.00),
        (-0.80, 0.00),
        (0.00, 0.65),
        (0.00, -0.65),
    ] {
        assert_eq!(
            hits_at_sdf(nx, ny),
            0,
            "Hole/exterior point ({nx}, {ny}) must have 0 triangle hits"
        );
    }
}

#[test]
fn dev_footer_whisper_mutually_exclusive_with_status_notice_and_first_boot_notice() {
    use crate::layout::SETTINGS_LIST_DEVELOPER;
    use crate::state::SystemLifecycleUiState;

    // Bottom feather keeps Row 4 focus beam (394 + 30 = 424) crisp while clipping cleanly above y = 439..461
    assert_eq!(SETTINGS_LIST_DEVELOPER.feather_bot0, 426.0);
    assert_eq!(SETTINGS_LIST_DEVELOPER.feather_bot_mid, 432.0);
    assert_eq!(SETTINGS_LIST_DEVELOPER.feather_bot_end, 438.0);

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    open_dev_options_in_harness(&mut h);
    // Clear Wi-Fi so Row 0 footer is "Requires Internet Wi-Fi" and tapping Row 0 triggers
    // transient status_notice "Set up Internet Wi-Fi first"
    h.engine.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            ..DevSyncConfigUi::default()
        }),
        h.now,
    );
    h.step_render(6);
    let baseline_verts = h.renderer.last_stats().text_verts;
    let whisper_len = h
        .engine
        .dev_footer_whisper()
        .expect("idle whisper present")
        .as_str()
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    assert!(whisper_len > 10);

    // Trigger "Set up Internet Wi-Fi first" (replaces whisper mutually exclusively, never both!)
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(
        h.engine.frame().status_notice.as_str(),
        "Set up Internet Wi-Fi first"
    );
    let notice_len = h
        .engine
        .frame()
        .status_notice
        .as_str()
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    h.step_render(2);
    let notice_verts = h.renderer.last_stats().text_verts;
    // If both lines rendered simultaneously, text_verts would jump by +6 * notice_len!
    // Under strict mutual exclusion, delta equals 6 * (notice_len - whisper_len).
    let expected_verts = baseline_verts as isize + 6 * (notice_len as isize - whisper_len as isize);
    assert_eq!(
        notice_verts as isize, expected_verts,
        "Footer whisper must emit 0 text verts while status_notice is active (got {notice_verts}, expected {expected_verts}, baseline {baseline_verts})"
    );
    assert_gc2000_frame_budget("dev-options-status-notice", h.renderer.last_stats());

    // Once the 3.0 s notice expires, the footer whisper returns cleanly at baseline_verts
    h.step_only(200);
    assert!(h.engine.frame().status_notice.is_empty());
    h.step_render(2);
    assert_eq!(h.renderer.last_stats().text_verts, baseline_verts);

    // Sticky first_boot_usb_notice also suppresses footer whisper mutually exclusively
    h.engine.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            first_boot_usb_notice: true,
            ..SystemLifecycleUiState::default()
        }),
        h.now,
    );
    assert!(h.engine.frame().confirm.first_boot_notice_visible);
    h.step_render(2);
    let first_boot_len = crate::state::FIRST_BOOT_USB_NOTICE
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    let expected_fb =
        baseline_verts as isize + 6 * (first_boot_len as isize - whisper_len as isize);
    assert_eq!(
        h.renderer.last_stats().text_verts as isize,
        expected_fb,
        "Footer whisper must emit 0 text verts while first_boot_notice_visible is true"
    );
}

#[test]
fn settings_subpage_transitions_and_carplay_wifi_meet_gc2000_budget_with_zero_vbo_growth() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.step_only(75);
    h.engine.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", true, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    h.engine.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet-5G"),
            saved_network_count: 1,
            queued_drives: 2,
            ..DevSyncConfigUi::default()
        }),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    h.warm_all();
    h.step_render(30);

    // 1. Settings(System) -> SettingsWifi: mid-transition u ~ 0.25 (frame 4) and u ~ 0.50 (frame 8) + settled
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.nav_stack().top(), NavRoute::SettingsWifi);
    h.step_render_budget(4, "push-wifi-u25");
    assert!((0.15..0.40).contains(&h.engine.frame().set_sub_u));
    assert!((0.05..0.95).contains(&h.engine.frame().subpage_w));
    h.step_render_budget(4, "push-wifi-u50");
    assert!((0.40..0.75).contains(&h.engine.frame().set_sub_u));
    h.step_assert_zero_vbo_grow("push-wifi-settle", 12);

    // 2. SettingsWifi -> SettingsCarPlayWifi + inline phone expansion + Pop back
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.nav_stack().top(), NavRoute::SettingsCarPlayWifi);
    h.step_render_budget(4, "push-carplay-wifi-u25");
    h.step_render_budget(4, "push-carplay-wifi-u50");
    h.step_assert_zero_vbo_grow("carplay-wifi-settled", 12);

    // Expand paired phone row inside SettingsCarPlayWifi
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.frame().expanded_phone_idx, Some(0));
    h.step_render_budget(10, "carplay-wifi-inline-expand");
    h.step_assert_zero_vbo_grow("carplay-wifi-inline-expand", 4);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    assert_eq!(h.engine.frame().expanded_phone_idx, None);

    // Pop SettingsCarPlayWifi -> SettingsWifi -> Settings(System)
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    assert_eq!(h.engine.nav_stack().top(), NavRoute::SettingsWifi);
    h.step_render_budget(4, "pop-carplay-wifi-u25");
    h.step_assert_zero_vbo_grow("pop-carplay-wifi-settle", 12);

    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    assert_eq!(
        h.engine.nav_stack().top(),
        NavRoute::Settings(SettingCategoryId::System)
    );
    h.step_render_budget(4, "pop-wifi-root-u25");
    h.step_render_budget(4, "pop-wifi-root-u50");
    h.step_assert_zero_vbo_grow("pop-wifi-root-settle", 14);
}
