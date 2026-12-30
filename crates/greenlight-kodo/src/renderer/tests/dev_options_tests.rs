//! GC2000 renderer budget, row-RLE QR vertex-budget, ADB SSH approval modal,
//! Home Stop 0 SSH IP hint, and zero-VBO-growth tests for Settings -> Developer Options.

use super::{Gc2000TestHarness, assert_gc2000_frame_budget, mock_gl};
use crate::state::{
    ConfirmKind, DevLiveSshState, DevLiveSshUi, DevQrPhase, DevSyncConfigUi, DevUploadState,
    DevUploadStatusUi, DevWifiSetupUi, HardKey, KodoInput, NavRoute, PairedDeviceUi, Screen,
    SettingCategoryId, SettingRowId, StackStr,
};

fn open_dev_options_in_harness(h: &mut Gc2000TestHarness) {
    h.step_only(75);
    h.engine.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_upload_logs: true,
            configured_ssid: StackStr::from_str_trunc("GarageNet-5G"),
            ssh_configured: true,
            trusted_ssh_count: 2,
            queued_drives: 2,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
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
fn dev_options_subpage_and_forget_confirm_meet_gc2000_budget_with_zero_vbo_growth() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    open_dev_options_in_harness(&mut h);

    // Activate Live SSH IP + open 48 s Authorize SSH window (6 rows scrollable) + Uploaded status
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
            error: StackStr::new(),
            auth_window_remaining_s: 48,
            trusted_ssh_count: Some(2),
        }),
        h.now,
    );
    assert_eq!(h.engine.active_settings_rows().len(), 6);
    h.step_render_budget(6, "dev-options-row0");

    // Step focus across all 6 rows and assert GC2000 budget + 0 VBO growth
    for row in 1..6 {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        assert_eq!(h.engine.frame().set_row_idx, row);
        h.step_render_budget(4, "dev-options-scroll");
        h.step_assert_zero_vbo_grow("dev-options-row", 3);
        let st = h.renderer.last_stats();
        assert!(st.ribbon_verts > 0 && st.text_verts > 120);
    }

    // Open ConfirmKind::ForgetHomeWifi from Row 5 (Cancel focus then destructive Forget focus)
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(
        h.engine.frame().confirm.active,
        Some(ConfirmKind::ForgetHomeWifi)
    );
    h.step_render_budget(12, "forget-home-wifi-cancel");
    h.step_assert_zero_vbo_grow("forget-home-wifi-cancel", 4);

    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    assert!(h.engine.frame().confirm.focus_right);
    h.step_render_budget(12, "forget-home-wifi-confirm");
    h.step_assert_zero_vbo_grow("forget-home-wifi-confirm", 4);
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
            error: StackStr::new(),
            auth_window_remaining_s: 60,
            trusted_ssh_count: Some(1),
        }),
        h.now,
    );
    // 0 paired phones -> Pair Phone + Home Wi-Fi SSH IP hint
    h.step_render_budget(6, "home-stop0-ssh-no-phones");
    h.step_assert_zero_vbo_grow("home-stop0-ssh-no-phones", 4);

    // 1 paired phone disconnected -> phone name + Home Wi-Fi SSH IP hint
    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    h.step_render_budget(6, "home-stop0-ssh-paired-phone");
    h.step_assert_zero_vbo_grow("home-stop0-ssh-paired-phone", 4);

    // Regular Ed25519 SSH approval modal across all 3 stops (Deny / Allow Once / Always Allow)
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

    // OpenSSH CA certificate approval modal across all 3 stops (Deny / Allow Once / Trust This CA)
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
fn dev_wifi_qr_v3_and_v4_row_rle_stay_under_vertex_budget_across_all_phases() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    open_dev_options_in_harness(&mut h);

    // Open SettingsDevWifiQr from Row 1
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.nav_stack().top(), NavRoute::SettingsDevWifiQr);

    // 1. Empty matrix ("Preparing QR…") renders cleanly within budget
    h.step_render_budget(8, "dev-qr-preparing");

    // 2. Real V3 29x29 SoftAP URL ('http://192.168.100.1:8790/?t=A7K9M2P4X3Q8')
    h.engine.handle_input(
        KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Waiting,
            url: StackStr::from_str_trunc("http://192.168.100.1:8790/?t=A7K9M2P4X3Q8"),
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            host_port: StackStr::new(),
            short_code: StackStr::from_str_trunc("A7K9-M2P4"),
            remaining_s: Some(298),
            saved_ssid: StackStr::new(),
            ssh_configured: false,
            error: StackStr::new(),
        }),
        h.now,
    );
    assert_eq!(h.engine.dev_state().qr.matrix.dim, 29);
    h.step_render_budget(6, "dev-qr-v3-waiting");
    let v3_stats = h.renderer.last_stats();
    assert_gc2000_frame_budget("dev-qr-v3-waiting", v3_stats);
    assert!(
        v3_stats.ribbon_verts < 2_500,
        "Row-RLE V3 QR must stay well below 2,500 ribbon verts, got {}",
        v3_stats.ribbon_verts
    );
    assert!(v3_stats.text_verts > 120);
    h.step_assert_zero_vbo_grow("dev-qr-v3-steady", 6);

    // 3. Longer V4 33x33 URL + PageOpened, Failed, and Saved phases
    let v4_url = "http://192.168.100.1:8790/?t=A7K9M2P4X3Q8Z9W1B2C3";
    for (phase, saved_ssid, err) in [
        (DevQrPhase::PageOpened, "", ""),
        (DevQrPhase::Failed, "", "Home Wi-Fi auth failed"),
        (DevQrPhase::Saved, "GarageNet-5G", ""),
    ] {
        h.engine.handle_input(
            KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                phase,
                url: StackStr::from_str_trunc(v4_url),
                ap_ssid: StackStr::from_str_trunc("Mazda Greenlight Wi-Fi"),
                host_port: StackStr::new(),
                short_code: StackStr::from_str_trunc("A7K9-M2P4"),
                remaining_s: Some(180),
                saved_ssid: StackStr::from_str_trunc(saved_ssid),
                ssh_configured: true,
                error: StackStr::from_str_trunc(err),
            }),
            h.now,
        );
        assert_eq!(h.engine.dev_state().qr.matrix.dim, 33);
        h.step_render_budget(4, "dev-qr-v4-phase");
        let st = h.renderer.last_stats();
        assert!(
            st.ribbon_verts < 3_000,
            "Row-RLE V4 QR must stay well below 3,000 ribbon verts, got {}",
            st.ribbon_verts
        );
        h.step_assert_zero_vbo_grow("dev-qr-v4-phase", 3);
    }
}

#[test]
fn ssh_auth_titles_fingerprints_and_forget_detail_never_truncate_in_real_msdf_metrics() {
    use crate::msdf::{FontWeight, MsdfAtlas, TextBatcher};
    use crate::renderer::overlays::{
        FORGET_HOME_WIFI_DETAIL, SSH_AUTH_LEFT_MAX_W, fit_ssh_auth_title_px,
        split_fingerprint_lines,
    };
    use crate::tokens::{FONT_ACTION, FONT_CONFIRM_TITLE, FONT_MICRO};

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

    // 2. Realistic AND worst-case wide 50-char OpenSSH SHA256 fingerprints wrap across <= 3 lines
    // with 100% character conservation (zero truncation / zero ellipsis)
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
}
