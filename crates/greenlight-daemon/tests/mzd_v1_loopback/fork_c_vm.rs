// SPDX-License-Identifier: GPL-3.0-or-later
//! Live `mzd-vm` protocol, Kodo GLES2 rendering, Reverse camera.shm, and ACC wake tests.

use super::harness::{
    ChildGuard, TempDirGuard, capture_mzd_vm_png, frame_xrgb_stats,
    is_skippable_foreign_arch_enoexec, resolve_mzd_vm_bin, send_cmd_expect_ack,
    spawn_live_vm_greenlightd,
};
use greenlight_daemon::mzd_adapter::{
    MzdGuestClient, mzd_vol_to_kodo, mzd_volume_ui_to_kodo_input,
};
use greenlight_kodo::state::{KodoEngine, VolHudPhase};
use mzd_protocol::{
    AckStatus, CAM_SHM_FILE, CameraSignalState, DISPLAY_SHM_FILE, DisplayPowerMode, DisplayShmHost,
    GUEST_CAP_BOOT_UI, GUEST_CAP_REVERSE_RENDER, HEALTHY_FILE, HalCommand, HalEvent, HalFrame,
    IgnitionState, MzdFlags, MzdInputEvent, ReverseSource, RotaryId, SimInject, VideoStandard,
};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn wait_for_hal_event(
    client: &mut MzdGuestClient,
    events: &mut Vec<HalEvent>,
    timeout: Duration,
    pred: impl Fn(&HalEvent) -> bool,
) {
    let mut frames = Vec::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline && !events.iter().any(&pred) {
        client.drain_hal(&mut frames);
        for f in frames.drain(..) {
            if let HalFrame::Event(ev) = f {
                events.push(ev);
            }
        }
        client.wait_readable(20);
    }
}

fn verify_vm_volume_and_coex(client: &mut MzdGuestClient, events: &mut Vec<HalEvent>) {
    send_cmd_expect_ack(
        client,
        HalCommand::SetNightTrimStep { step: -3 },
        AckStatus::Ok,
        events,
    );
    send_cmd_expect_ack(
        client,
        HalCommand::SetRadioCoex {
            wifi_priority: true,
        },
        AckStatus::Ok,
        events,
    );
    send_cmd_expect_ack(
        client,
        HalCommand::SetRadioCoex {
            wifi_priority: false,
        },
        AckStatus::Ok,
        events,
    );

    events.clear();
    send_cmd_expect_ack(
        client,
        HalCommand::SimInject(SimInject::Input(MzdInputEvent::rotary(
            200,
            RotaryId::Volume,
            2,
            0,
        ))),
        AckStatus::Ok,
        events,
    );
    wait_for_hal_event(client, events, Duration::from_millis(500), |e| {
        matches!(e, HalEvent::VolumeUi(_))
    });
    let vol_ui = events
        .iter()
        .find_map(|e| match e {
            HalEvent::VolumeUi(ui) => Some(*ui),
            _ => None,
        })
        .expect("mzd-vm must emit EvtVolumeUi on volume knob turn");
    assert!(vol_ui.user_initiated);
    let mut engine = KodoEngine::new_live();
    engine.handle_input(mzd_volume_ui_to_kodo_input(vol_ui), 1.0);
    assert_ne!(engine.frame().volume.phase, VolHudPhase::Hidden);
    assert_eq!(
        engine.frame().volume.level,
        mzd_vol_to_kodo(vol_ui.level, vol_ui.max_level)
    );

    let mut inputs = Vec::new();
    thread::sleep(Duration::from_millis(120));
    client.drain_input(&mut inputs);
    assert!(
        !inputs.iter().any(|ev| ev.code == RotaryId::Volume as u8),
        "mzd-protocol 0.4.0 must not echo L1-owned volume knob events onto input.sock"
    );
}

fn verify_vm_reverse_and_boot_menu_interlock(
    client: &mut MzdGuestClient,
    events: &mut Vec<HalEvent>,
) {
    events.clear();
    send_cmd_expect_ack(
        client,
        HalCommand::SimInject(SimInject::Reverse {
            engaged: true,
            source: ReverseSource::Sim,
        }),
        AckStatus::Ok,
        events,
    );
    assert!(client.read_state().is_reverse());
    assert!(!client.read_state().is_drm_failover());
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HalEvent::YieldDrmMaster { .. })),
        "CAP_REVERSE_RENDER=1 opt-out must not emit EvtYieldDrmMaster"
    );

    // Explicitly sending CmdGuestReady(caps = 0) re-enables safe-by-default cooperative yield!
    events.clear();
    send_cmd_expect_ack(
        client,
        HalCommand::GuestReady { caps: 0 },
        AckStatus::Ok,
        events,
    );
    wait_for_hal_event(client, events, Duration::from_millis(500), |e| {
        matches!(e, HalEvent::YieldDrmMaster { .. })
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HalEvent::YieldDrmMaster { .. })),
        "explicit CmdGuestReady(0) during Reverse must re-enable cooperative EvtYieldDrmMaster"
    );
    send_cmd_expect_ack(client, HalCommand::DrmYielded, AckStatus::Ok, events);
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline && !client.read_state().is_drm_failover() {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(client.read_state().is_drm_failover());

    send_cmd_expect_ack(
        client,
        HalCommand::EnterBootMenu,
        AckStatus::BlockedByInterlock,
        events,
    );

    send_cmd_expect_ack(
        client,
        HalCommand::SimInject(SimInject::Reverse {
            engaged: false,
            source: ReverseSource::Sim,
        }),
        AckStatus::Ok,
        events,
    );
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline
        && (client.read_state().is_reverse() || client.read_state().is_drm_failover())
    {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!client.read_state().is_reverse());
    assert!(!client.read_state().is_drm_failover());
    send_cmd_expect_ack(client, HalCommand::EnterBootMenu, AckStatus::Ok, events);
}

pub fn run_live_mzd_vm_loopback() {
    let Some((vm_bin, explicit_env)) = resolve_mzd_vm_bin("fork_c_live_mzd_vm_loopback") else {
        return;
    };

    let tmp = TempDirGuard::new("mzd-vm");
    let run_dir = tmp.path().join("run");
    let guest_dir = tmp.path().join("guest");
    fs::create_dir_all(&run_dir).unwrap();
    fs::create_dir_all(&guest_dir).unwrap();

    let mut cmd = Command::new(&vm_bin);
    cmd.args(["run", "--run-dir"])
        .arg(&run_dir)
        .arg("--data-dir")
        .arg(&guest_dir)
        .args(["--guest-id", "greenlight", "--", "/bin/sleep", "30"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _guard = match ChildGuard::spawn_in_process_group(&mut cmd) {
        Ok(g) => g,
        Err(e) if is_skippable_foreign_arch_enoexec(explicit_env, &e) => {
            eprintln!("skipping auto-discovered foreign-arch mzd-vm ({e})");
            return;
        }
        Err(e) => panic!("spawn mzd-vm ({}): {e}", vm_bin.display()),
    };

    let mut client = MzdGuestClient::new(&run_dir);
    assert!(
        client.connect_with_wait(Duration::from_secs(2)),
        "failed to connect to live mzd-vm under {}",
        run_dir.display()
    );

    let mut frames = Vec::new();
    let mut got_hello = false;
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && !got_hello {
        client.drain_hal(&mut frames);
        for f in frames.drain(..) {
            if matches!(f, HalFrame::Hello(_)) {
                got_hello = true;
            }
        }
        if !got_hello {
            client.wait_readable(20);
        }
    }
    assert!(got_hello, "mzd-vm must emit EvtHello on connect");

    let mut events = Vec::new();
    send_cmd_expect_ack(
        &mut client,
        HalCommand::GuestReady {
            caps: GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI,
        },
        AckStatus::Ok,
        &mut events,
    );
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline
        && (!client.read_state().is_guest_ready() || !run_dir.join(HEALTHY_FILE).is_file())
    {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(client.read_state().is_guest_ready());
    assert!(run_dir.join(HEALTHY_FILE).is_file());

    verify_vm_volume_and_coex(&mut client, &mut events);
    verify_vm_reverse_and_boot_menu_interlock(&mut client, &mut events);
}

pub fn run_renders_kodo_via_mzd_display() {
    let Some((vm_bin, explicit_env)) =
        resolve_mzd_vm_bin("mzd_vm_live_greenlightd_renders_kodo_via_mzd_display")
    else {
        return;
    };

    let tmp = TempDirGuard::new("kodo-render");
    let run_dir = tmp.path().join("run");
    let data_dir = tmp.path().join("data");
    let script_path = tmp.path().join("scenario.txt");
    let shot_png = tmp.path().join("kodo-home.png");
    fs::write(
        &script_path,
        "wait-ready 15000\nsleep 350\nreverse on\nsleep 300\nreverse off\nsleep 350\nacc off\n",
    )
    .unwrap();

    let out = match Command::new(&vm_bin)
        .args(["run", "--run-dir"])
        .arg(&run_dir)
        .arg("--data-dir")
        .arg(&data_dir)
        .args(["--guest-id", "greenlight", "--script"])
        .arg(&script_path)
        .arg("--exit-after-script")
        .arg("--screenshot-on-end")
        .arg(&shot_png)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_greenlightd"))
        .args(["--cmu", "--exit-on-shutdown"])
        .output()
    {
        Ok(o) => o,
        Err(e) if is_skippable_foreign_arch_enoexec(explicit_env, &e) => {
            eprintln!("skipping auto-discovered foreign-arch mzd-vm ({e})");
            return;
        }
        Err(e) => panic!("run greenlightd under mzd-vm: {e}"),
    };

    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "mzd-vm + greenlightd failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(
        stderr.contains("source=guest("),
        "mzd-vm screenshot must come from live Guest Kodo frame, got:\n{stderr}"
    );
    let png_bytes = fs::read(&shot_png).expect("read rendered Kodo PNG");
    assert!(
        png_bytes.len() > 20_000 && png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected valid non-empty 800x480 Kodo PNG, got {} bytes",
        png_bytes.len()
    );
}

fn verify_reverse_camera_and_nosignal(
    vm_bin: &Path,
    run_dir: &Path,
    tmp_dir: &Path,
    injector: &mut MzdGuestClient,
    dpy_shm: &DisplayShmHost,
    pixels: &mut [u32],
    events: &mut Vec<HalEvent>,
) {
    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::Reverse {
            engaged: true,
            source: ReverseSource::Sim,
        }),
        AckStatus::Ok,
        events,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut rev_stats = (0.0, 0.0, 0.0);
    while Instant::now() < deadline {
        if dpy_shm.read_latest_xrgb(pixels).is_some() {
            rev_stats = frame_xrgb_stats(pixels);
            if rev_stats.0 > 35.0 && rev_stats.2 > 10.0 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    let rev_snap = injector.read_state();
    assert!(rev_snap.is_reverse());
    assert!(
        !rev_snap.is_drm_failover(),
        "greenlightd under mzd-vm must opt into GUEST_CAP_REVERSE_RENDER=1 (zero L1 DRM failover)"
    );
    assert!(
        rev_stats.0 > 35.0 && rev_stats.2 > 10.0,
        "expected live Kodo Reverse frame compositing simulated camera.shm RGB565, got avg_luma={:.1} nonblack={:.1}% colorful={:.1}%",
        rev_stats.0,
        rev_stats.1,
        rev_stats.2
    );

    let rev_png = tmp_dir.join("reverse-locked.png");
    let (rev_stderr, rev_bytes) = capture_mzd_vm_png(vm_bin, run_dir, &rev_png);
    assert!(
        rev_stderr.contains("source=guest("),
        "Reverse screenshot must come from live Guest Kodo frame (non-failover), got:\n{rev_stderr}"
    );
    assert!(
        rev_bytes.len() > 20_000,
        "expected rich 800x480 Kodo Reverse PNG, got {} bytes",
        rev_bytes.len()
    );

    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::CameraSignal {
            signal: CameraSignalState::NoSignal,
            standard: VideoStandard::Ntsc,
            power_good: false,
        }),
        AckStatus::Ok,
        events,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut nosig_stats = (99.0, 100.0, 100.0);
    while Instant::now() < deadline {
        if dpy_shm.read_latest_xrgb(pixels).is_some() {
            nosig_stats = frame_xrgb_stats(pixels);
            if nosig_stats.2 < 1.0 && nosig_stats.0 < 15.0 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !injector.read_state().is_drm_failover(),
        "NoSignal during Reverse must stay in Guest Kodo Reverse (no L1 failover)"
    );
    assert!(
        nosig_stats.2 < 1.0 && nosig_stats.0 < 15.0,
        "NoSignal must clear stale camera pixels cleanly, got avg_luma={:.1} colorful={:.1}%",
        nosig_stats.0,
        nosig_stats.2
    );

    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::CameraSignal {
            signal: CameraSignalState::Locked,
            standard: VideoStandard::Ntsc,
            power_good: true,
        }),
        AckStatus::Ok,
        events,
    );
    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::Reverse {
            engaged: false,
            source: ReverseSource::Sim,
        }),
        AckStatus::Ok,
        events,
    );
    thread::sleep(Duration::from_millis(250));
}

fn verify_acc_off_sleep_and_acc_on_wake(
    vm_bin: &Path,
    run_dir: &Path,
    tmp_dir: &Path,
    injector: &mut MzdGuestClient,
    dpy_shm: &DisplayShmHost,
    pixels: &mut [u32],
    home_stats: (f64, f64),
    events: &mut Vec<HalEvent>,
) {
    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::Acc {
            on: false,
            ignition: IgnitionState::Off,
        }),
        AckStatus::Ok,
        events,
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let s = injector.read_state();
        if !s.is_acc_on()
            && s.display_power_mode() == DisplayPowerMode::Quiescing
            && s.has_flag(MzdFlags::SCREEN_OFF)
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let off_snap = injector.read_state();
    assert!(!off_snap.is_acc_on());
    assert_eq!(
        off_snap.display_power_mode(),
        DisplayPowerMode::Quiescing,
        "ACC Off must transition Layer-1 DisplayPowerMode into Quiescing"
    );
    assert!(
        off_snap.has_flag(MzdFlags::SCREEN_OFF),
        "Kodo sleep exhale on ACC Off must request SCREEN_OFF"
    );
    assert_eq!(
        off_snap.scrim_alpha, 0,
        "ACC Off power-sleep fades hardware LVDS PWM without arming user scrim_alpha"
    );
    let dark_deadline = Instant::now() + Duration::from_secs(1);
    let mut off_luma = 255.0;
    while Instant::now() < dark_deadline {
        if dpy_shm.read_latest_xrgb(pixels).is_some() {
            off_luma = frame_xrgb_stats(pixels).0;
            if off_luma < 2.0 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        off_luma < 2.0,
        "ACC Off sleep frame must be dark, got avg_luma={off_luma:.1}"
    );

    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::Acc {
            on: true,
            ignition: IgnitionState::Run,
        }),
        AckStatus::Ok,
        events,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let s = injector.read_state();
        if s.is_acc_on()
            && s.display_power_mode() == DisplayPowerMode::Awake
            && !s.has_flag(MzdFlags::SCREEN_OFF)
            && s.scrim_alpha == 0
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let on_snap = injector.read_state();
    assert!(on_snap.is_acc_on());
    assert_eq!(
        on_snap.display_power_mode(),
        DisplayPowerMode::Awake,
        "ACC On must restore Layer-1 DisplayPowerMode to Awake"
    );
    assert!(
        !on_snap.has_flag(MzdFlags::SCREEN_OFF),
        "ACC On must clear SCREEN_OFF without requiring touch"
    );
    assert_eq!(on_snap.scrim_alpha, 0, "ACC On must clear scrim_alpha");

    let (home_luma, home_nonblack) = home_stats;
    if home_luma > 8.0 && home_nonblack > 10.0 {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut wake_stats = (0.0, 0.0, 0.0);
        while Instant::now() < deadline {
            if dpy_shm.read_latest_xrgb(pixels).is_some() {
                wake_stats = frame_xrgb_stats(pixels);
                if wake_stats.0 > 8.0 && wake_stats.1 > 10.0 {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            wake_stats.0 > 8.0 && wake_stats.1 > 10.0,
            "Kodo UI must wake immediately on ACC On without touch (home_luma={home_luma:.1}, wake_luma={:.1}, wake_nonblack={:.1}%)",
            wake_stats.0,
            wake_stats.1
        );
    }

    let wake_png = tmp_dir.join("acc-on-wake.png");
    let (wake_stderr, _) = capture_mzd_vm_png(vm_bin, run_dir, &wake_png);
    assert!(
        wake_stderr.contains("source=guest("),
        "ACC On screenshot must come from live Guest Kodo frame, got:\n{wake_stderr}"
    );
}

pub fn run_reverse_camera_shm_and_acc_off_on_wake() {
    let Some((vm_bin, explicit_env)) =
        resolve_mzd_vm_bin("mzd_vm_live_greenlightd_reverse_camera_shm_and_acc_off_on_wake")
    else {
        return;
    };

    let tmp = TempDirGuard::new("rev-cam-acc");
    let run_dir = tmp.path().join("run");
    let data_dir = tmp.path().join("data");
    let Some((_guard, mut injector)) =
        spawn_live_vm_greenlightd(&vm_bin, explicit_env, &run_dir, &data_dir, None)
    else {
        return;
    };

    let dpy_shm = DisplayShmHost::open_readonly(&run_dir.join(DISPLAY_SHM_FILE))
        .expect("open mzd-vm display.shm");
    assert!(
        run_dir.join(CAM_SHM_FILE).is_file(),
        "mzd-vm must publish simulated /run/mzd/camera.shm"
    );

    let mut pixels = vec![0u32; 800 * 480];
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && dpy_shm.current_seq() < 5 {
        thread::sleep(Duration::from_millis(15));
    }
    thread::sleep(Duration::from_millis(250));
    assert!(dpy_shm.read_latest_xrgb(&mut pixels).is_some());
    let (home_luma, home_nonblack, _) = frame_xrgb_stats(&pixels);

    let mut events = Vec::new();
    verify_reverse_camera_and_nosignal(
        &vm_bin,
        &run_dir,
        tmp.path(),
        &mut injector,
        &dpy_shm,
        &mut pixels,
        &mut events,
    );
    verify_acc_off_sleep_and_acc_on_wake(
        &vm_bin,
        &run_dir,
        tmp.path(),
        &mut injector,
        &dpy_shm,
        &mut pixels,
        (home_luma, home_nonblack),
        &mut events,
    );
}
