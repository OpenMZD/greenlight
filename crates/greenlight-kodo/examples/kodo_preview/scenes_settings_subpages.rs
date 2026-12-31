//! Settings subpage Horizon Depth Step motion, CarPlay Wi-Fi back-stack subpage,
//! mutually exclusive y=450 footer/notice, and calm Developer Options visual suite (`--settings-subpages`).

use greenlight_kodo::state::{
    DevLiveSshState, DevLiveSshUi, DevSyncConfigUi, DevUploadState, DevUploadStatusUi, HardKey,
    KodoEngine, KodoInput, ManualUploadTransport, NavRoute, PairedDeviceUi, Screen,
    SettingCategoryId, SettingRowId, StackStr,
};
use mzd_protocol::{IgnitionState, VehicleGear};

use super::host::{PreviewHarness, step_settled};

fn make_base_engine(wt: &mut f64, configured_wifi: bool, queued_drives: u8) -> KodoEngine {
    let mut e = KodoEngine::new_live();
    e.handle_input(KodoInput::WakeSleep { awake: true }, *wt);
    e.handle_input(KodoInput::CarPlayConnected(true), *wt);
    e.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alex's iPhone")),
        *wt,
    );
    e.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", true, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    e.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 42,
            date_label: StackStr::from_str_trunc("MON · DEC 21"),
            clock_valid: true,
            outside_temp_f: Some(68),
        },
        *wt,
    );
    e.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), *wt);
    e.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e.handle_input(
        KodoInput::DevSyncConfigSnapshot(DevSyncConfigUi {
            developer_mode: true,
            auto_download_updates: true,
            auto_upload_logs: true,
            configured_ssid: if configured_wifi {
                StackStr::from_str_trunc("GarageNet-5G")
            } else {
                StackStr::new()
            },
            saved_network_count: u8::from(configured_wifi),
            ssh_configured: configured_wifi,
            trusted_ssh_count: if configured_wifi { 2 } else { 0 },
            queued_drives,
            ap_ssid: StackStr::from_str_trunc("Mazda-Greenlight-8F3A"),
            manual_upload_transport: ManualUploadTransport::CompanionRelayOnly,
        }),
        *wt,
    );
    step_settled(&mut e, 65, wt);
    e.handle_input(KodoInput::GoScreen(Screen::Settings), *wt);
    e.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        *wt,
    );
    e.handle_input(KodoInput::KeyPress(HardKey::Down), *wt);
    step_settled(&mut e, 45, wt);
    e
}

pub fn run_settings_subpages_suite(h: &mut PreviewHarness) -> Result<(), String> {
    let mut wt = 1.0f64;

    // 01. Wi-Fi & Updates (settled, all 5 rows, Row 4 focus beam y=424 vs y=450 footer)
    let mut e1 = make_base_engine(&mut wt, true, 0);
    e1.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e1, 45, &mut wt);
    assert_eq!(e1.nav_route(), NavRoute::SettingsWifi);
    assert_eq!(e1.active_settings_rows().len(), 5);
    e1.handle_input(KodoInput::CommanderRotate(4), wt);
    step_settled(&mut e1, 35, &mut wt);
    h.shot("01-wifi-updates-5rows-row4-focus", &e1)?;

    // 02. CarPlay Wi-Fi pushed sub-view (< CarPlay Wi-Fi, no Horizon Ridge, paired phones)
    let mut e2 = make_base_engine(&mut wt, true, 0);
    e2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e2, 40, &mut wt);
    e2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e2, 45, &mut wt);
    assert_eq!(e2.nav_route(), NavRoute::SettingsCarPlayWifi);
    h.shot("02-carplay-wifi-pushed-subpage", &e2)?;

    // 03. CarPlay Wi-Fi inline phone expansion parity
    e2.handle_input(KodoInput::CommanderRotate(1), wt);
    e2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e2, 35, &mut wt);
    h.shot("03-carplay-wifi-inline-expanded", &e2)?;

    // 04. Developer Options idle (unconfigured Wi-Fi: calm copy + "Requires Internet Wi-Fi")
    let mut e4 = make_base_engine(&mut wt, false, 0);
    let dev_idx = e4
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions");
    e4.handle_input(KodoInput::CommanderRotate(dev_idx as i8), wt);
    e4.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e4, 45, &mut wt);
    assert_eq!(e4.nav_route(), NavRoute::SettingsDeveloper);
    h.shot("04-dev-options-idle-unconfigured", &e4)?;

    // 05. Developer Options active "Set up Internet Wi-Fi first" notice at y=450 (zero overlap!)
    e4.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e4, 2, &mut wt);
    assert_eq!(
        e4.frame().status_notice.as_str(),
        "Set up Internet Wi-Fi first"
    );
    h.shot("05-dev-options-notice-zero-overlap", &e4)?;

    // 06. Developer Options live SSH (198.51.100.42) + 58s countdown + 2 queued ›
    let mut e6 = make_base_engine(&mut wt, true, 2);
    let dev_idx6 = e6
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions");
    e6.handle_input(KodoInput::CommanderRotate(dev_idx6 as i8), wt);
    e6.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e6, 40, &mut wt);
    e6.handle_input(
        KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
            state: DevUploadState::Idle,
            queued_drives: 2,
            last_upload_age: StackStr::new(),
            detail: StackStr::new(),
        }),
        wt,
    );
    e6.handle_input(
        KodoInput::DevLiveSshUpdate(DevLiveSshUi {
            state: DevLiveSshState::Active,
            ip_addr: StackStr::from_str_trunc("198.51.100.42"),
            reachable_ips: StackStr::from_str_trunc("198.51.100.42"),
            error: StackStr::new(),
            ssh_auth_error: StackStr::new(),
            auth_window_remaining_s: 58,
            trusted_ssh_count: Some(2),
        }),
        wt,
    );
    step_settled(&mut e6, 10, &mut wt);
    h.shot("06-dev-options-live-ssh-58s-queued", &e6)?;

    // 07. Mid-transition Push snapshot (~100 ms = 6 frames into Settings -> Wi-Fi & Updates push)
    let mut e7 = make_base_engine(&mut wt, true, 0);
    e7.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    assert_eq!(e7.nav_route(), NavRoute::SettingsWifi);
    step_settled(&mut e7, 6, &mut wt);
    h.shot("07-push-transition-100ms-midflight", &e7)?;

    // 08. Mid-transition Pop snapshot (~100 ms = 6 frames into Wi-Fi & Updates -> Settings pop)
    step_settled(&mut e7, 30, &mut wt);
    e7.handle_input(KodoInput::KeyPress(HardKey::Back), wt);
    assert_eq!(
        e7.nav_route(),
        NavRoute::Settings(SettingCategoryId::System)
    );
    step_settled(&mut e7, 6, &mut wt);
    h.shot("08-pop-transition-100ms-midflight", &e7)
}
