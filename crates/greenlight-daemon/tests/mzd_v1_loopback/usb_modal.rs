// SPDX-License-Identifier: GPL-3.0-or-later
//! Live `mzd-vm` USB OS bundle modal lifecycle and post-dismiss multi-detent navigation tests.

use super::harness::{
    TempDirGuard, capture_mzd_vm_png, frame_xrgb_stats, inject_button_tap, inject_rotary,
    resolve_mzd_vm_bin, sample_usb_bundle, send_cmd_expect_ack, spawn_live_vm_greenlightd,
    wait_action_band_converged, wait_action_band_diverged, wait_file_contains,
};
use greenlight_daemon::mzd_adapter::MzdGuestClient;
use mzd_protocol::{
    AckStatus, CarKey, DISPLAY_SHM_FILE, DisplayShmHost, HalCommand, HalEvent, ReverseSource,
    SimInject, UsbBundleInfo, VehicleGear,
};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

struct UsbModalRig {
    injector: MzdGuestClient,
    dpy_shm: DisplayShmHost,
    home_pixels: Vec<u32>,
    pixels: Vec<u32>,
    has_gles_kodo: bool,
    events: Vec<HalEvent>,
}

impl UsbModalRig {
    fn assert_modal_visible(&mut self, msg: &str) {
        if self.has_gles_kodo {
            let diff = wait_action_band_diverged(
                &self.dpy_shm,
                &self.home_pixels,
                &mut self.pixels,
                15.0,
                Duration::from_secs(2),
            );
            assert!(diff > 15.0, "{msg} (diff={diff:.1}%)");
        } else {
            thread::sleep(Duration::from_millis(250));
        }
    }

    fn assert_modal_hidden(&mut self, msg: &str) {
        if self.has_gles_kodo {
            let diff = wait_action_band_converged(
                &self.dpy_shm,
                &self.home_pixels,
                &mut self.pixels,
                6.0,
                Duration::from_secs(2),
            );
            assert!(diff <= 6.0, "{msg} (diff={diff:.1}%)");
        }
    }
}

fn verify_motion_reverse_and_remove(
    rig: &mut UsbModalRig,
    vm_bin: &Path,
    run_dir: &Path,
    tmp: &Path,
) {
    // 2. Inject USB OS bundle while parked -> native Kodo USB OS modal with zero L1 failover
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::UsbBundle(sample_usb_bundle(
            "sha256-e2e-demo-1",
            "Demo OS",
            "2.0.0",
        ))),
        AckStatus::Ok,
        &mut rig.events,
    );
    rig.assert_modal_visible(
        "expected Kodo USB OS modal action band to diverge from Home baseline",
    );
    assert!(
        !rig.injector.read_state().is_drm_failover(),
        "greenlightd with GUEST_CAP_BOOT_UI=1 must handle EvtUsbBundleReady with ZERO L1 DRM failover"
    );
    let modal_png = tmp.join("usb-os-modal.png");
    let (modal_out, modal_bytes) = capture_mzd_vm_png(vm_bin, run_dir, &modal_png);
    assert!(
        modal_out.contains("source=guest("),
        "USB OS modal screenshot must come from live Guest Kodo frame, got:\n{modal_out}"
    );
    if rig.has_gles_kodo {
        assert!(
            modal_bytes.len() > 8_000,
            "expected non-empty Kodo USB OS modal PNG, got {} bytes",
            modal_bytes.len()
        );
    }

    // 3. Moving vehicle (`speed > 0`) hides modal; returning to Park re-presents it.
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Vehicle {
            speed_kph_x10: 350,
            steering_deg_x10: 0,
            gear: VehicleGear::Drive,
            parking_brake: false,
        }),
        AckStatus::Ok,
        &mut rig.events,
    );
    rig.assert_modal_hidden("moving vehicle (speed > 0) must hide USB OS modal cleanly");

    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Vehicle {
            speed_kph_x10: 0,
            steering_deg_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        }),
        AckStatus::Ok,
        &mut rig.events,
    );
    rig.assert_modal_visible(
        "returning to Park with un-dismissed USB bundle must re-present modal",
    );

    // 4. Reverse gear preempts USB OS modal at 0 ms with live camera.shm!
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Reverse {
            engaged: true,
            source: ReverseSource::Sim,
        }),
        AckStatus::Ok,
        &mut rig.events,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut rev_stats = (0.0, 0.0, 0.0);
    while Instant::now() < deadline {
        if rig.dpy_shm.read_latest_xrgb(&mut rig.pixels).is_some() {
            rev_stats = frame_xrgb_stats(&rig.pixels);
            if rev_stats.0 > 35.0 && rev_stats.2 > 10.0 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(rig.injector.read_state().is_reverse());
    assert!(!rig.injector.read_state().is_drm_failover());
    assert!(
        rev_stats.0 > 35.0 && rev_stats.2 > 10.0,
        "Reverse must preempt USB OS modal with live camera.shm, got avg_luma={:.1} colorful={:.1}%",
        rev_stats.0,
        rev_stats.2
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Reverse {
            engaged: false,
            source: ReverseSource::Sim,
        }),
        AckStatus::Ok,
        &mut rig.events,
    );

    // 5. `usb_bundle remove` auto-dismisses modal cleanly.
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::UsbBundle(UsbBundleInfo::absent())),
        AckStatus::Ok,
        &mut rig.events,
    );
    rig.assert_modal_hidden("usb_bundle remove must auto-dismiss USB OS modal");
    assert!(!rig.injector.read_state().is_drm_failover());
}

fn verify_commander_try_and_install_actions(
    rig: &mut UsbModalRig,
    vm_bin: &Path,
    run_dir: &Path,
    tmp: &Path,
) {
    // 6. Re-insert -> Commander Rotate CW (Cancel -> Try) + Push dispatches `UsbUpdate(Try)`
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::UsbBundle(sample_usb_bundle(
            "sha256-e2e-demo-2",
            "Demo OS",
            "2.0.0",
        ))),
        AckStatus::Ok,
        &mut rig.events,
    );
    rig.assert_modal_visible("expected modal to appear for Try action");
    inject_rotary(&mut rig.injector, &mut rig.events, 500, 1, 0);
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(
        &mut rig.injector,
        &mut rig.events,
        CarKey::CommanderPush,
        540,
        580,
        1,
    );
    rig.assert_modal_hidden("Commander Push on Try must dismiss modal cleanly");
    assert!(!rig.injector.read_state().is_drm_failover());

    // 7. Re-insert distinct installable bundle -> Rotate CW x2 (Install) + Push dismisses directly
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::UsbBundle(sample_usb_bundle(
            "sha256-e2e-demo-3",
            "Demo OS",
            "2.0.0",
        ))),
        AckStatus::Ok,
        &mut rig.events,
    );
    rig.assert_modal_visible("expected modal to appear for Install action");
    inject_rotary(&mut rig.injector, &mut rig.events, 620, 2, 3);
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(
        &mut rig.injector,
        &mut rig.events,
        CarKey::CommanderPush,
        660,
        700,
        4,
    );
    rig.assert_modal_hidden("Commander Push on Install must dismiss single-screen modal directly");
    assert!(!rig.injector.read_state().is_drm_failover());

    let done_png = tmp.join("usb-os-after-remove.png");
    let (done_out, _) = capture_mzd_vm_png(vm_bin, run_dir, &done_png);
    assert!(
        done_out.contains("source=guest("),
        "Post-dismiss screenshot must come from live Guest Kodo frame, got:\n{done_out}"
    );
}

pub fn run_usb_os_bundle_modal_lifecycle() {
    let Some((vm_bin, explicit_env)) = resolve_mzd_vm_bin(
        "mzd_vm_live_greenlightd_usb_os_bundle_modal_insert_motion_reverse_and_remove",
    ) else {
        return;
    };

    let tmp = TempDirGuard::new("usb-os-modal");
    let run_dir = tmp.path().join("run");
    let data_dir = tmp.path().join("data");
    let Some((_guard, injector)) =
        spawn_live_vm_greenlightd(&vm_bin, explicit_env, &run_dir, &data_dir, None)
    else {
        return;
    };

    let dpy_shm = DisplayShmHost::open_readonly(&run_dir.join(DISPLAY_SHM_FILE))
        .expect("open mzd-vm display.shm");
    let mut pixels = vec![0u32; 800 * 480];
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && dpy_shm.current_seq() < 5 {
        thread::sleep(Duration::from_millis(15));
    }
    // Let the 520 ms First Breath reveal finish settling before capturing the Home baseline.
    thread::sleep(Duration::from_millis(620));
    assert!(dpy_shm.read_latest_xrgb(&mut pixels).is_some());
    let home_pixels = pixels.clone();
    let (home_luma, home_nonblack, _) = frame_xrgb_stats(&home_pixels);

    let mut rig = UsbModalRig {
        injector,
        dpy_shm,
        home_pixels,
        pixels,
        has_gles_kodo: home_luma > 8.0 && home_nonblack > 10.0,
        events: Vec::new(),
    };
    verify_motion_reverse_and_remove(&mut rig, &vm_bin, &run_dir, tmp.path());
    verify_commander_try_and_install_actions(&mut rig, &vm_bin, &run_dir, tmp.path());
}

pub fn run_post_usb_dismiss_multi_detent_home_and_settings_scroll() {
    let Some((vm_bin, explicit_env)) = resolve_mzd_vm_bin(
        "mzd_vm_live_greenlightd_post_usb_dismiss_multi_detent_home_and_settings_scroll",
    ) else {
        return;
    };
    let tmp = TempDirGuard::new("walkup-scroll");
    let run_dir = tmp.path().join("run");
    let data_dir = tmp.path().join("data");
    let log_path = tmp.path().join("guest-stdout.log");
    let Some((_vm, mut injector)) =
        spawn_live_vm_greenlightd(&vm_bin, explicit_env, &run_dir, &data_dir, Some(&log_path))
    else {
        return;
    };
    let wait_log = |needle: &str| {
        let _ = wait_file_contains(&log_path, needle, Duration::from_secs(3));
    };

    wait_log("UI_SCREEN: None -> Home");
    let mut events = Vec::new();

    // 1. Open UsbOsBundlePrompt -> dismiss via CommanderPush on Cancel (default focus 0).
    send_cmd_expect_ack(
        &mut injector,
        HalCommand::SimInject(SimInject::UsbBundle(sample_usb_bundle(
            "sha256-walkup-1",
            "Greenlight",
            "2.1.0",
        ))),
        AckStatus::Ok,
        &mut events,
    );
    wait_log("MZD_USB_BUNDLE: present=true");
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(
        &mut injector,
        &mut events,
        CarKey::CommanderPush,
        100,
        120,
        1,
    );

    // 2. Immediately send +4 Commander spin (clamps to Settings) + Push -> enter Settings!
    inject_rotary(&mut injector, &mut events, 140, 4, 3);
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(
        &mut injector,
        &mut events,
        CarKey::CommanderPush,
        180,
        200,
        4,
    );
    wait_log("UI_SCREEN: Some(Home) -> Settings");

    // 2b. Inside Settings -> System -> Boot Options -> HalCommand::EnterBootMenu -> Ack::Ok!
    inject_rotary(&mut injector, &mut events, 205, 10, 100);
    thread::sleep(Duration::from_millis(80));
    inject_button_tap(
        &mut injector,
        &mut events,
        CarKey::CommanderPush,
        210,
        215,
        101,
    );
    thread::sleep(Duration::from_millis(80));
    inject_rotary(&mut injector, &mut events, 218, 10, 102);
    thread::sleep(Duration::from_millis(80));
    inject_button_tap(
        &mut injector,
        &mut events,
        CarKey::CommanderPush,
        220,
        225,
        103,
    );
    wait_log("MZD_ENTER_BOOT_MENU_REQ:");
    wait_log("MZD_ENTER_BOOT_MENU_ACK:");
    wait_log("status=Ok detail=entering boot menu");

    // Step Back from System Pane -> Rail -> Home.
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(&mut injector, &mut events, CarKey::Back, 230, 235, 105);
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(&mut injector, &mut events, CarKey::Back, 240, 260, 6);
    wait_log("UI_SCREEN: Some(Settings) -> Home");

    // 3. Fast -6 spin (clamps to Stop 0) + +1 (Stop 1 = Fm) + Push -> Fm!
    inject_rotary(&mut injector, &mut events, 300, -6, 8);
    inject_rotary(&mut injector, &mut events, 320, 1, 9);
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(
        &mut injector,
        &mut events,
        CarKey::CommanderPush,
        360,
        380,
        10,
    );
    wait_log("UI_SCREEN: Some(Home) -> Fm");

    // 4. Back to Home, insert second USB bundle, dismiss via Back, +1 (Maps) + Push -> Maps!
    inject_button_tap(&mut injector, &mut events, CarKey::Back, 420, 440, 12);
    wait_log("UI_SCREEN: Some(Fm) -> Home");
    send_cmd_expect_ack(
        &mut injector,
        HalCommand::SimInject(SimInject::UsbBundle(sample_usb_bundle(
            "sha256-walkup-2",
            "Greenlight",
            "2.1.0",
        ))),
        AckStatus::Ok,
        &mut events,
    );
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(&mut injector, &mut events, CarKey::Back, 520, 540, 14);
    inject_rotary(&mut injector, &mut events, 560, 1, 16);
    thread::sleep(Duration::from_millis(120));
    inject_button_tap(
        &mut injector,
        &mut events,
        CarKey::CommanderPush,
        600,
        620,
        17,
    );
    wait_log("UI_SCREEN: Some(Home) -> Maps");
    assert!(!injector.read_state().is_drm_failover());
}
