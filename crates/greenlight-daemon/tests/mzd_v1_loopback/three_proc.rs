// SPDX-License-Identifier: GPL-3.0-or-later
//! Live 3-process E2E loopback (`mzd-vm` + `cprxd --sim` + `greenlightd --cmu`).

use super::harness::{
    ChildGuard, TempDirGuard, find_cprxd_sim_bin, find_mzd_vm_bin, inject_button_tap,
    read_exact_until_stop, require_real_3proc_test, send_cmd_expect_ack, wait_file_contains,
    wait_guest_ready,
};
use greenlight_carplay::{
    ContinuityEvent, ContinuityMessage, ContinuityUnixConn, Entity, format_nmea_sentence,
};
use greenlight_daemon::mzd_adapter::MzdGuestClient;
use mzd_protocol::{
    AckStatus, CAM_SHM_FILE, CarKey, DISPLAY_SHM_FILE, GnssFixObservation, GnssFixQuality,
    HalCommand, HalEvent, IgnitionState, InputPhase, MzdFlags, MzdInputEvent, ReverseSource,
    RotaryId, SAFETY_VALID_TPMS, SafetyAdasEvent, SimInject, TimeObservation, TimeSource,
    VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
};
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct ThreeProcRig {
    _tmp: TempDirGuard,
    vm_bin: PathBuf,
    mzd_dir: PathBuf,
    gl_log_path: PathBuf,
    cprxd_log_path: PathBuf,
    injector: MzdGuestClient,
    events: Vec<HalEvent>,
    cprxd_stdin: Option<ChildStdin>,
    vm_stdin: Option<ChildStdin>,
    vm_guard: Option<ChildGuard>,
    cprxd_guard: Option<ChildGuard>,
    gl_guard: Option<ChildGuard>,
    vpu_stop: Arc<AtomicBool>,
    vpu_idr_count: Arc<AtomicU64>,
    vpu_thread: Option<JoinHandle<()>>,
    obs_stop: Arc<AtomicBool>,
    obs_events: Arc<Mutex<Vec<ContinuityEvent>>>,
    obs_thread: Option<JoinHandle<()>>,
}

impl ThreeProcRig {
    fn spawn(vm_bin: PathBuf, cprxd_bin: &Path) -> Self {
        let tmp = TempDirGuard::new("3p");
        let mzd_dir = tmp.path().join("mzd");
        let data_dir = tmp.path().join("data");
        let cprx_dir = tmp.path().join("cprxd");
        fs::create_dir_all(&mzd_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&cprx_dir).unwrap();

        let vpu_sock_path = tmp.path().join("vpu-stream.sock");
        let (vpu_stop, vpu_idr_count, vpu_thread) = spawn_vpu_listener(&vpu_sock_path);

        let mut vm_cmd = Command::new(&vm_bin);
        vm_cmd
            .args(["run", "--run-dir"])
            .arg(&mzd_dir)
            .arg("--data-dir")
            .arg(&data_dir)
            .args(["--guest-id", "greenlight", "--interactive"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut vm_guard =
            ChildGuard::spawn_in_process_group(&mut vm_cmd).expect("spawn real mzd-vm");
        let vm_stdin = vm_guard.child.stdin.take();

        let mut injector = MzdGuestClient::new(&mzd_dir);
        assert!(
            injector.connect_with_wait(Duration::from_secs(4)),
            "failed to connect injector to real mzd-vm under {}",
            mzd_dir.display()
        );
        let mut events = Vec::new();
        send_cmd_expect_ack(
            &mut injector,
            HalCommand::SimInject(SimInject::Acc {
                on: false,
                ignition: IgnitionState::Off,
            }),
            AckStatus::Ok,
            &mut events,
        );
        send_cmd_expect_ack(
            &mut injector,
            HalCommand::SimInject(SimInject::DoorUnlockWake),
            AckStatus::Ok,
            &mut events,
        );
        let prewake_snap = injector.read_state();
        assert!(!prewake_snap.is_acc_on(), "expected ACC=OFF in pre-wake");
        assert!(
            prewake_snap.has_flag(MzdFlags::STEALTH_DARK),
            "expected STEALTH_DARK flag set after door-wake"
        );

        let cprxd_log_path = tmp.path().join("cprxd.log");
        let cprxd_log_file = fs::File::create(&cprxd_log_path).expect("create cprxd.log");
        let mut cprxd_cmd = Command::new(cprxd_bin);
        cprxd_cmd
            .args(["--sim", "--run-dir"])
            .arg(&cprx_dir)
            .arg("--vpu-sock")
            .arg(&vpu_sock_path)
            .arg("--start-audio-output-unready")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::from(cprxd_log_file));
        let mut cprxd_guard =
            ChildGuard::spawn_in_process_group(&mut cprxd_cmd).expect("spawn real cprxd --sim");
        let cprxd_stdin = cprxd_guard.child.stdin.take();

        let cprx_ctl_sock = cprx_dir.join("control.sock");
        let cprx_hid_sock = cprx_dir.join("hid.sock");
        let wait_sock_dl = Instant::now() + Duration::from_secs(4);
        while Instant::now() < wait_sock_dl && (!cprx_ctl_sock.exists() || !cprx_hid_sock.exists())
        {
            thread::sleep(Duration::from_millis(15));
        }
        assert!(
            cprx_ctl_sock.exists() && cprx_hid_sock.exists(),
            "real cprxd --sim did not bind control.sock & hid.sock in time"
        );

        let (obs_stop, obs_events, obs_thread) = spawn_continuity_observer(cprx_ctl_sock);

        let gl_log_path = tmp.path().join("greenlightd.log");
        let gl_log_out = fs::File::create(&gl_log_path).expect("create greenlightd.log");
        let gl_log_err = gl_log_out.try_clone().expect("clone greenlightd.log");
        let mut gl_cmd = Command::new(env!("CARGO_BIN_EXE_greenlightd"));
        gl_cmd
            .args(["--cmu", "--exit-on-shutdown"])
            .env("MZD_RUN_DIR", &mzd_dir)
            .env("MZD_GUEST_ID", "greenlight")
            .env("MZD_GUEST_DIR", &data_dir)
            .env("MZD_DRM_DEVICE", "virtual:800x480@60")
            .env("MZD_SIM_DISPLAY_SHM", mzd_dir.join(DISPLAY_SHM_FILE))
            .env("CPRX_RUN_DIR", &cprx_dir)
            .stdout(Stdio::from(gl_log_out))
            .stderr(Stdio::from(gl_log_err));
        let gl_guard =
            ChildGuard::spawn_in_process_group(&mut gl_cmd).expect("spawn real greenlightd");
        wait_guest_ready(&mut injector, Duration::from_secs(15));

        Self {
            _tmp: tmp,
            vm_bin,
            mzd_dir,
            gl_log_path,
            cprxd_log_path,
            injector,
            events,
            cprxd_stdin,
            vm_stdin,
            vm_guard: Some(vm_guard),
            cprxd_guard: Some(cprxd_guard),
            gl_guard: Some(gl_guard),
            vpu_stop,
            vpu_idr_count,
            vpu_thread: Some(vpu_thread),
            obs_stop,
            obs_events,
            obs_thread: Some(obs_thread),
        }
    }

    fn send_cprxd(&mut self, line: &str) {
        let stdin = self.cprxd_stdin.as_mut().expect("cprxd stdin open");
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn wait_obs_screen_owner(&self, target: Entity, min_idx: usize, timeout: Duration) -> usize {
        let dl = Instant::now() + timeout;
        while Instant::now() < dl {
            if let Ok(guard) = self.obs_events.lock() {
                for (i, ev) in guard.iter().enumerate().skip(min_idx) {
                    if let ContinuityEvent::ModesChanged { snapshot } = ev
                        && snapshot.carplay_connected
                        && snapshot.screen_owner == target
                        && snapshot.screen_permanent_owner == target
                    {
                        return i + 1;
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let dump = self
            .obs_events
            .lock()
            .map(|g| format!("{:?}", &g[min_idx.min(g.len())..]))
            .unwrap_or_default();
        let gl_tail = fs::read_to_string(&self.gl_log_path).unwrap_or_default();
        let cprx_tail = fs::read_to_string(&self.cprxd_log_path).unwrap_or_default();
        panic!(
            "timed out waiting for cprxd --sim ModesChanged screen_owner={target:?}, got: {dump}\n--- greenlightd.log ---\n{gl_tail}\n--- cprxd.log ---\n{cprx_tail}"
        );
    }

    fn wait_obs_main_audio_owner(
        &self,
        screen_owner: Entity,
        audio_owner: Entity,
        min_idx: usize,
        timeout: Duration,
    ) -> usize {
        let dl = Instant::now() + timeout;
        while Instant::now() < dl {
            if let Ok(guard) = self.obs_events.lock() {
                for (i, ev) in guard.iter().enumerate().skip(min_idx) {
                    if let ContinuityEvent::ModesChanged { snapshot } = ev
                        && snapshot.carplay_connected
                        && snapshot.screen_owner == screen_owner
                        && snapshot.main_audio_owner == audio_owner
                    {
                        return i + 1;
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let dump = self
            .obs_events
            .lock()
            .map(|g| format!("{:?}", &g[min_idx.min(g.len())..]))
            .unwrap_or_default();
        let gl_tail = fs::read_to_string(&self.gl_log_path).unwrap_or_default();
        let cprx_tail = fs::read_to_string(&self.cprxd_log_path).unwrap_or_default();
        panic!(
            "timed out waiting for ModesChanged(screen={screen_owner:?}, main_audio={audio_owner:?}), got: {dump}\n--- greenlightd.log ---\n{gl_tail}\n--- cprxd.log ---\n{cprx_tail}"
        );
    }

    fn night_barrier(&mut self, enabled: bool) {
        let mark = self.obs_events.lock().map(|g| g.len()).unwrap_or(0);
        send_cmd_expect_ack(
            &mut self.injector,
            HalCommand::SimInject(SimInject::Illumination {
                night_mode: enabled,
                dimmer_level: if enabled { 10 } else { 100 },
            }),
            AckStatus::Ok,
            &mut self.events,
        );
        let dl = Instant::now() + Duration::from_secs(4);
        while Instant::now() < dl {
            if let Ok(guard) = self.obs_events.lock() {
                for ev in guard.iter().skip(mark) {
                    if matches!(ev, ContinuityEvent::NightModeAck { enabled: got } if *got == enabled)
                    {
                        return;
                    }
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        let dump = self
            .obs_events
            .lock()
            .map(|g| format!("{:?}", &g[mark.min(g.len())..]))
            .unwrap_or_default();
        panic!("timed out waiting for cprxd --sim NightModeAck(enabled={enabled}), got: {dump}");
    }

    fn shutdown_processes(&mut self) {
        self.obs_stop.store(true, Ordering::SeqCst);
        self.vpu_stop.store(true, Ordering::SeqCst);
        if let Some(mut stdin) = self.cprxd_stdin.take() {
            let _ = writeln!(stdin, "quit");
            let _ = stdin.flush();
        }
        drop(self.vm_stdin.take());
        if let Some(t) = self.obs_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.vpu_thread.take() {
            let _ = t.join();
        }
        drop(self.gl_guard.take());
        drop(self.cprxd_guard.take());
        drop(self.vm_guard.take());
    }
}

impl Drop for ThreeProcRig {
    fn drop(&mut self) {
        self.shutdown_processes();
    }
}

fn spawn_vpu_listener(vpu_sock_path: &Path) -> (Arc<AtomicBool>, Arc<AtomicU64>, JoinHandle<()>) {
    let vpu_listener = UnixListener::bind(vpu_sock_path).expect("bind vpu-stream.sock");
    vpu_listener
        .set_nonblocking(true)
        .expect("vpu listener nonblocking");
    let vpu_stop = Arc::new(AtomicBool::new(false));
    let vpu_idr_count = Arc::new(AtomicU64::new(0));
    let stop_bg = Arc::clone(&vpu_stop);
    let idr_bg = Arc::clone(&vpu_idr_count);
    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            match vpu_listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).expect("vpu stream blocking");
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                    let mut len_buf = [0u8; 4];
                    while !stop_bg.load(Ordering::Acquire) {
                        if !read_exact_until_stop(&mut stream, &mut len_buf, &stop_bg) {
                            break;
                        }
                        let len = u32::from_le_bytes(len_buf) as usize;
                        assert!(
                            (8..=1024 * 1024).contains(&len),
                            "unexpected VPU H.264 frame length: {len}"
                        );
                        let mut payload = vec![0u8; len];
                        if !read_exact_until_stop(&mut stream, &mut payload, &stop_bg) {
                            break;
                        }
                        assert_eq!(
                            &payload[..4],
                            &[0, 0, 0, 1],
                            "expected Annex-B H.264 start code on --vpu-sock"
                        );
                        idr_bg.fetch_add(1, Ordering::SeqCst);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (vpu_stop, vpu_idr_count, handle)
}

fn spawn_continuity_observer(
    obs_sock: PathBuf,
) -> (
    Arc<AtomicBool>,
    Arc<Mutex<Vec<ContinuityEvent>>>,
    JoinHandle<()>,
) {
    let obs_events: Arc<Mutex<Vec<ContinuityEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let obs_stop = Arc::new(AtomicBool::new(false));
    let events_bg = Arc::clone(&obs_events);
    let stop_bg = Arc::clone(&obs_stop);
    let handle = thread::spawn(move || {
        let mut conn =
            ContinuityUnixConn::connect(&obs_sock).expect("connect observer control.sock");
        let _ = conn.set_read_timeout(Some(Duration::from_millis(50)));
        while !stop_bg.load(Ordering::Acquire) {
            match conn.recv() {
                Ok(Some(env)) => {
                    if let ContinuityMessage::Event(ev) = env.body
                        && let Ok(mut guard) = events_bg.lock()
                    {
                        guard.push(ev);
                    }
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
    });
    (obs_stop, obs_events, handle)
}

fn phase1_prewake_and_acc_on(rig: &mut ThreeProcRig) {
    wait_file_contains(
        &rig.cprxd_log_path,
        "AUDIO_OUTPUT_READY: sim=true ready=false",
        Duration::from_secs(4),
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Acc {
            on: true,
            ignition: IgnitionState::Run,
        }),
        AckStatus::Ok,
        &mut rig.events,
    );
    wait_file_contains(
        &rig.cprxd_log_path,
        "AUDIO_OUTPUT_READY: sim=true ready=true",
        Duration::from_secs(4),
    );
}

fn phase2_carplay_attach_and_hid(rig: &mut ThreeProcRig) {
    rig.send_cprxd("attach \"Test iPhone\" 02:00:00:00:00:01");
    let idr1_dl = Instant::now() + Duration::from_secs(4);
    while Instant::now() < idr1_dl && rig.vpu_idr_count.load(Ordering::SeqCst) < 1 {
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        rig.vpu_idr_count.load(Ordering::SeqCst) >= 1,
        "expected real cprxd --sim to write first H.264 IDR on --vpu-sock"
    );
    wait_file_contains(
        &rig.gl_log_path,
        "CARPLAY_SESSION: live=true",
        Duration::from_secs(4),
    );
    inject_button_tap(
        &mut rig.injector,
        &mut rig.events,
        CarKey::Nav,
        900,
        920,
        100,
    );
    wait_file_contains(&rig.gl_log_path, "-> CarPlay (", Duration::from_secs(4));

    rig.send_cprxd("route-guidance active left 250 \"Main St\" --speed-limit 50");
    wait_file_contains(
        &rig.gl_log_path,
        "HUD_NAV_FWD: state=Active maneuver=Left dist_m=250 road=\"Main St\" speed_limit_kph=Some(50)",
        Duration::from_secs(4),
    );

    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Input(MzdInputEvent::touch(
            1_000,
            0,
            InputPhase::Down,
            240,
            200,
            1,
        ))),
        AckStatus::Ok,
        &mut rig.events,
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Input(MzdInputEvent::touch(
            1_016,
            0,
            InputPhase::Up,
            240,
            200,
            2,
        ))),
        AckStatus::Ok,
        &mut rig.events,
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Input(MzdInputEvent::rotary(
            1_032,
            RotaryId::Commander,
            1,
            3,
        ))),
        AckStatus::Ok,
        &mut rig.events,
    );
    wait_file_contains(
        &rig.cprxd_log_path,
        "HID_FIRST_TOUCH",
        Duration::from_secs(4),
    );
    let cprxd_txt = wait_file_contains(
        &rig.cprxd_log_path,
        "HID_FIRST_KNOB",
        Duration::from_secs(4),
    );
    assert!(
        !cprxd_txt.contains("HID_PARSE_ERR"),
        "expected 0 HID_PARSE_ERR in real cprxd --sim log:\n{cprxd_txt}"
    );
}

fn phase2b_clock_sync(rig: &mut ThreeProcRig) {
    rig.send_cprxd("time 1765315200000 -360 0");
    wait_file_contains(
        &rig.gl_log_path,
        "GREENLIGHT_CLOCK_SYNC: state=selected source=phone transport=iap2_device_time",
        Duration::from_secs(4),
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::TimeObservation(TimeObservation {
            source: TimeSource::Gnss,
            valid: true,
            observed_mono_ms: 0,
            utc_ms: Some(1_765_315_205_000),
            utc_offset_min: None,
            dst_offset_min: None,
            uncertainty_ms: Some(50),
        })),
        AckStatus::Ok,
        &mut rig.events,
    );
    wait_file_contains(
        &rig.gl_log_path,
        "GREENLIGHT_CLOCK_SYNC: state=selected source=gnss ",
        Duration::from_secs(4),
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::TimeObservation(TimeObservation::invalid(
            TimeSource::Gnss,
            0,
        ))),
        AckStatus::Ok,
        &mut rig.events,
    );
    let mut gl_clock_final =
        wait_file_contains(&rig.gl_log_path, "hw_sink=false", Duration::from_secs(4));
    let phone_reselect_dl = Instant::now() + Duration::from_secs(4);
    while Instant::now() < phone_reselect_dl
        && gl_clock_final
            .matches("GREENLIGHT_CLOCK_SYNC: state=selected source=phone ")
            .count()
            < 2
    {
        thread::sleep(Duration::from_millis(20));
        gl_clock_final = fs::read_to_string(&rig.gl_log_path).unwrap_or_default();
    }
    assert!(
        gl_clock_final
            .matches("GREENLIGHT_CLOCK_SYNC: state=selected source=phone ")
            .count()
            >= 2,
        "expected greenlightd to fall back from invalidated GNSS to Phone time:\n{gl_clock_final}"
    );
    assert!(
        !gl_clock_final.contains("action=set_system_clock")
            && !gl_clock_final.contains("action=rtc_write"),
        "simulator must NEVER mutate host CLOCK_REALTIME or /dev/rtc0:\n{gl_clock_final}"
    );
}

fn sample_gnss_fixes() -> (GnssFixObservation, GnssFixObservation) {
    let valid_gngga =
        format_nmea_sentence("GNGGA,123519.00,4304.4820,N,08924.0720,W,1,09,0.9,266.0,M,-34.0,M,,")
            .trim_end_matches(['\r', '\n'])
            .to_string();
    let valid_gnrmc = format_nmea_sentence(
        "GNRMC,123519.00,A,4304.4820,N,08924.0720,W,012.5,180.5,231226,003.1,W,A",
    )
    .trim_end_matches(['\r', '\n'])
    .to_string();
    let valid = GnssFixObservation {
        observed_mono_ms: 0,
        utc_ms: Some(1_765_315_210_000),
        fix_quality: GnssFixQuality::Gps,
        satellites: 9,
        lat_e7: Some(430_747_000),
        lon_e7: Some(-894_012_000),
        alt_mm: Some(266_000),
        geoid_sep_mm: Some(-34_000),
        speed_cm_s: Some(643),
        heading_mdeg: Some(180_500),
        hdop_e2: Some(90),
        nmea_sentences: vec![valid_gngga, valid_gnrmc],
    };

    let void_gngga = format_nmea_sentence("GNGGA,123520.00,,,,,0,00,99.99,,,,,,")
        .trim_end_matches(['\r', '\n'])
        .to_string();
    let void_gnrmc = format_nmea_sentence("GNRMC,123520.00,V,,,,,,,231226,,,N")
        .trim_end_matches(['\r', '\n'])
        .to_string();
    let void_fix = GnssFixObservation {
        observed_mono_ms: 0,
        utc_ms: Some(1_765_315_211_000),
        fix_quality: GnssFixQuality::Invalid,
        satellites: 0,
        lat_e7: None,
        lon_e7: None,
        alt_mm: None,
        geoid_sep_mm: None,
        speed_cm_s: None,
        heading_mdeg: None,
        hdop_e2: Some(9_999),
        nmea_sentences: vec![void_gngga, void_gnrmc],
    };
    (valid, void_fix)
}

fn phase2c_gnss_to_carplay_location(rig: &mut ThreeProcRig) {
    let (valid_gnss_fix, void_gnss_fix) = sample_gnss_fixes();

    // Step 1: Inactive gating before iOS `0xFFFA` (`location on`).
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::GnssFix(valid_gnss_fix.clone())),
        AckStatus::Ok,
        &mut rig.events,
    );
    wait_file_contains(
        &rig.gl_log_path,
        "GNSS_FIX_STATE: locked=true quality=Gps sats=9 nmea=2",
        Duration::from_secs(4),
    );
    rig.night_barrier(true);
    let cprxd_s1 = fs::read_to_string(&rig.cprxd_log_path).unwrap_or_default();
    assert!(
        !cprxd_s1.contains("LOCATION_TX_ACTIVE")
            && !cprxd_s1.contains("SIM_LOCATION_TX")
            && !cprxd_s1.contains("LOCATION_TX_ERR"),
        "expected zero location TX/err before iOS StartLocationInformation:\n{cprxd_s1}"
    );

    // Step 2: Selective mask `gga rmc` + talker normalization (`$GNGGA` -> `$GPGGA`).
    rig.send_cprxd("location on gga rmc");
    wait_file_contains(
        &rig.gl_log_path,
        "CARPLAY_LOCATION_CONTROL: active=true gpgga=true gprmc=true gpvtg=false gphdt=false",
        Duration::from_secs(4),
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::GnssFix(valid_gnss_fix.clone())),
        AckStatus::Ok,
        &mut rig.events,
    );
    wait_file_contains(
        &rig.cprxd_log_path,
        "LOCATION_TX_ACTIVE: sim=true source=ipc sentences=2 kinds=GPGGA,GPRMC",
        Duration::from_secs(4),
    );
    let cprxd_s2 = wait_file_contains(
        &rig.cprxd_log_path,
        "SIM_LOCATION_TX: source=ipc sentences=2 kinds=GPGGA,GPRMC total_batches=1 total_sentences=2",
        Duration::from_secs(4),
    );
    let step2_tx_at = Instant::now();
    assert!(
        !cprxd_s2.contains("LOCATION_TX_ERR"),
        "expected zero LOCATION_TX_ERR in Step 2:\n{cprxd_s2}"
    );

    // Step 3: Full mask `gga+rmc+hdt` + synthesized `$GPHDT`.
    rig.send_cprxd("location on");
    wait_file_contains(
        &rig.gl_log_path,
        "CARPLAY_LOCATION_CONTROL: active=true gpgga=true gprmc=true gpvtg=false gphdt=true",
        Duration::from_secs(4),
    );
    if let Some(rem) = Duration::from_millis(550).checked_sub(step2_tx_at.elapsed()) {
        thread::sleep(rem);
    }
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::GnssFix(valid_gnss_fix.clone())),
        AckStatus::Ok,
        &mut rig.events,
    );
    let cprxd_s3 = wait_file_contains(
        &rig.cprxd_log_path,
        "SIM_LOCATION_TX: source=ipc sentences=3 kinds=GPGGA,GPRMC,GPHDT total_batches=2 total_sentences=5",
        Duration::from_secs(4),
    );
    let step3_tx_at = Instant::now();
    assert!(
        !cprxd_s3.contains("LOCATION_TX_ERR"),
        "expected zero LOCATION_TX_ERR in Step 3:\n{cprxd_s3}"
    );

    // Step 4: Void-fix fail-closed rejection.
    if let Some(rem) = Duration::from_millis(550).checked_sub(step3_tx_at.elapsed()) {
        thread::sleep(rem);
    }
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::GnssFix(void_gnss_fix)),
        AckStatus::Ok,
        &mut rig.events,
    );
    wait_file_contains(
        &rig.gl_log_path,
        "GNSS_FIX_STATE: locked=false",
        Duration::from_secs(4),
    );
    rig.night_barrier(false);
    let cprxd_s4 = fs::read_to_string(&rig.cprxd_log_path).unwrap_or_default();
    assert_eq!(
        cprxd_s4.matches("SIM_LOCATION_TX:").count(),
        2,
        "void GNSS fix must NOT increase SIM_LOCATION_TX count:\n{cprxd_s4}"
    );
    assert!(
        !cprxd_s4.contains("LOCATION_TX_ERR"),
        "expected zero LOCATION_TX_ERR in Step 4:\n{cprxd_s4}"
    );

    // Step 5: `location off` (`0xFFFC`) re-gating.
    rig.send_cprxd("location off");
    wait_file_contains(
        &rig.gl_log_path,
        "CARPLAY_LOCATION_CONTROL: active=false gpgga=false gprmc=false gpvtg=false gphdt=false",
        Duration::from_secs(4),
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::GnssFix(valid_gnss_fix)),
        AckStatus::Ok,
        &mut rig.events,
    );
    let relock_dl = Instant::now() + Duration::from_secs(4);
    let mut gl_relock = fs::read_to_string(&rig.gl_log_path).unwrap_or_default();
    while Instant::now() < relock_dl
        && gl_relock
            .matches("GNSS_FIX_STATE: locked=true quality=Gps sats=9 nmea=2")
            .count()
            < 2
    {
        thread::sleep(Duration::from_millis(15));
        gl_relock = fs::read_to_string(&rig.gl_log_path).unwrap_or_default();
    }
    assert!(
        gl_relock
            .matches("GNSS_FIX_STATE: locked=true quality=Gps sats=9 nmea=2")
            .count()
            >= 2,
        "expected GNSS_FIX_STATE: locked=true re-acquisition in Step 5:\n{gl_relock}"
    );
    rig.night_barrier(true);
    rig.night_barrier(false);
    let cprxd_s5 = fs::read_to_string(&rig.cprxd_log_path).unwrap_or_default();
    assert_eq!(
        cprxd_s5.matches("SIM_LOCATION_TX:").count(),
        2,
        "post-location-off valid GNSS fix must NOT leak into SIM_LOCATION_TX:\n{cprxd_s5}"
    );
    assert!(
        !cprxd_s5.contains("LOCATION_TX_ERR"),
        "expected zero LOCATION_TX_ERR in Step 5:\n{cprxd_s5}"
    );
}

fn phase2d_vehicle_warnings_and_tpms(rig: &mut ThreeProcRig) {
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::VehicleWarnings(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        })),
        AckStatus::Ok,
        &mut rig.events,
    );
    let gl_warn_open = wait_file_contains(
        &rig.gl_log_path,
        "MZD_VEHICLE_WARNINGS: active=2 mask=0x201 critical_modal=true",
        Duration::from_secs(4),
    );
    assert!(
        !gl_warn_open.contains("UI_SCREEN: Some(CarPlay) ->"),
        "Critical warning modal over live CarPlay must NOT drop or leave CarPlay screen:\n{gl_warn_open}"
    );
    inject_button_tap(
        &mut rig.injector,
        &mut rig.events,
        CarKey::CommanderPush,
        1_800,
        1_820,
        8,
    );
    let gl_warn_acked = wait_file_contains(
        &rig.gl_log_path,
        "MZD_VEHICLE_WARNINGS: active=2 mask=0x201 critical_modal=false",
        Duration::from_secs(4),
    );
    assert!(
        !gl_warn_acked.contains("UI_SCREEN: Some(CarPlay) ->"),
        "Dismissing Critical warning modal via OK must stay in live CarPlay with 0 screen drop:\n{gl_warn_acked}"
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::VehicleWarnings(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: 0,
            ..Default::default()
        })),
        AckStatus::Ok,
        &mut rig.events,
    );
    let gl_warn_clear1 = wait_file_contains(
        &rig.gl_log_path,
        "MZD_VEHICLE_WARNINGS: active=0 mask=0x0 critical_modal=false",
        Duration::from_secs(4),
    );
    let clear_count_before_0120 = gl_warn_clear1
        .matches("MZD_VEHICLE_WARNINGS: active=0 mask=0x0 critical_modal=false")
        .count();

    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::SafetyAndAdas(SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 1,
            tpms_lamp: 1,
            ..Default::default()
        })),
        AckStatus::Ok,
        &mut rig.events,
    );
    let gl_tpms_low = wait_file_contains(
        &rig.gl_log_path,
        "MZD_VEHICLE_WARNINGS: active=1 mask=0x200 critical_modal=false",
        Duration::from_secs(4),
    );
    assert!(
        !gl_tpms_low.contains("UI_SCREEN: Some(CarPlay) ->"),
        "0x0120 Low Tire Pressure must stay quiet in live CarPlay:\n{gl_tpms_low}"
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::SafetyAndAdas(SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 2,
            tpms_lamp: 2,
            ..Default::default()
        })),
        AckStatus::Ok,
        &mut rig.events,
    );
    let gl_tpms_malf = wait_file_contains(
        &rig.gl_log_path,
        "MZD_VEHICLE_WARNINGS: active=1 mask=0x400 critical_modal=false",
        Duration::from_secs(4),
    );
    assert!(
        !gl_tpms_malf.contains("UI_SCREEN: Some(CarPlay) ->"),
        "0x0120 TPMS System Malfunction must stay quiet in live CarPlay:\n{gl_tpms_malf}"
    );
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::SafetyAndAdas(SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 0,
            tpms_lamp: 0,
            tpms_buzzer: 0,
            ..Default::default()
        })),
        AckStatus::Ok,
        &mut rig.events,
    );
    let dl_clear = Instant::now() + Duration::from_secs(4);
    let mut cleared_0120 = false;
    while Instant::now() < dl_clear {
        let txt = fs::read_to_string(&rig.gl_log_path).unwrap_or_default();
        if txt
            .matches("MZD_VEHICLE_WARNINGS: active=0 mask=0x0 critical_modal=false")
            .count()
            > clear_count_before_0120
        {
            cleared_0120 = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        cleared_0120,
        "timed out waiting for 0x0120 TPMS clear back to active=0 in {}:\n{}",
        rig.gl_log_path.display(),
        fs::read_to_string(&rig.gl_log_path).unwrap_or_default()
    );
}

fn wait_log_matches_at_least(path: &Path, needle: &str, min_count: usize, timeout: Duration) {
    let dl = Instant::now() + timeout;
    loop {
        let txt = fs::read_to_string(path).unwrap_or_default();
        if txt.matches(needle).count() >= min_count {
            return;
        }
        assert!(
            Instant::now() < dl,
            "timed out waiting for >= {min_count} occurrences of {needle:?} in {}:\n{txt}",
            path.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn phase2e_audio_output_ready_toggle(rig: &mut ThreeProcRig) {
    // Live CarPlay is active with TAU ready (MainAudio=Controller). Injecting Layer-1
    // SimInject::AudioOutputReady { ready: false -> true -> false -> true } into mzd-vm 0.4.9
    // must propagate through state.shm + EvtAudio -> greenlightd -> cprxd --sim v0.4.8,
    // reclaiming MainAudio to Accessory while keeping CarPlay Screen live on Controller.
    let gl_before = fs::read_to_string(&rig.gl_log_path).unwrap_or_default();
    let cprx_before = fs::read_to_string(&rig.cprxd_log_path).unwrap_or_default();
    let mut gl_false = gl_before
        .matches("CARPLAY_AUDIO_OUTPUT_READY_TX: ready=false")
        .count();
    let mut gl_true = gl_before
        .matches("CARPLAY_AUDIO_OUTPUT_READY_TX: ready=true")
        .count();
    let mut cprx_false = cprx_before
        .matches("AUDIO_OUTPUT_READY: sim=true ready=false")
        .count();
    let mut cprx_true = cprx_before
        .matches("AUDIO_OUTPUT_READY: sim=true ready=true")
        .count();

    let obs_mark = rig.obs_events.lock().map(|g| g.len()).unwrap_or(0);
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::AudioOutputReady { ready: false }),
        AckStatus::Ok,
        &mut rig.events,
    );
    let snap_off = rig.injector.read_state();
    assert!(snap_off.has_flag(MzdFlags::HAS_AUDIO_OUTPUT_READY));
    assert!(!snap_off.is_audio_output_ready());

    gl_false += 1;
    cprx_false += 1;
    wait_log_matches_at_least(
        &rig.gl_log_path,
        "CARPLAY_AUDIO_OUTPUT_READY_TX: ready=false",
        gl_false,
        Duration::from_secs(4),
    );
    wait_log_matches_at_least(
        &rig.cprxd_log_path,
        "AUDIO_OUTPUT_READY: sim=true ready=false",
        cprx_false,
        Duration::from_secs(4),
    );
    let _ = rig.wait_obs_main_audio_owner(
        Entity::Controller,
        Entity::Accessory,
        obs_mark,
        Duration::from_secs(4),
    );

    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::AudioOutputReady { ready: true }),
        AckStatus::Ok,
        &mut rig.events,
    );
    assert!(rig.injector.read_state().is_audio_output_ready());
    gl_true += 1;
    cprx_true += 1;
    wait_log_matches_at_least(
        &rig.gl_log_path,
        "CARPLAY_AUDIO_OUTPUT_READY_TX: ready=true",
        gl_true,
        Duration::from_secs(4),
    );
    wait_log_matches_at_least(
        &rig.cprxd_log_path,
        "AUDIO_OUTPUT_READY: sim=true ready=true",
        cprx_true,
        Duration::from_secs(4),
    );

    // Second false -> true cycle proves repeated mid-session toggling stays edge-accurate.
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::AudioOutputReady { ready: false }),
        AckStatus::Ok,
        &mut rig.events,
    );
    assert!(!rig.injector.read_state().is_audio_output_ready());
    gl_false += 1;
    cprx_false += 1;
    wait_log_matches_at_least(
        &rig.gl_log_path,
        "CARPLAY_AUDIO_OUTPUT_READY_TX: ready=false",
        gl_false,
        Duration::from_secs(4),
    );
    wait_log_matches_at_least(
        &rig.cprxd_log_path,
        "AUDIO_OUTPUT_READY: sim=true ready=false",
        cprx_false,
        Duration::from_secs(4),
    );

    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::AudioOutputReady { ready: true }),
        AckStatus::Ok,
        &mut rig.events,
    );
    assert!(rig.injector.read_state().is_audio_output_ready());
    gl_true += 1;
    cprx_true += 1;
    wait_log_matches_at_least(
        &rig.gl_log_path,
        "CARPLAY_AUDIO_OUTPUT_READY_TX: ready=true",
        gl_true,
        Duration::from_secs(4),
    );
    wait_log_matches_at_least(
        &rig.cprxd_log_path,
        "AUDIO_OUTPUT_READY: sim=true ready=true",
        cprx_true,
        Duration::from_secs(4),
    );
}

fn phase3_favorites_hot_toggle(rig: &mut ThreeProcRig) {
    let obs_mark_away = rig.obs_events.lock().map(|g| g.len()).unwrap_or(0);
    inject_button_tap(
        &mut rig.injector,
        &mut rig.events,
        CarKey::Favorites,
        2_000,
        2_020,
        10,
    );
    wait_file_contains(
        &rig.gl_log_path,
        "UI_SCREEN: Some(CarPlay) -> Home",
        Duration::from_secs(4),
    );
    let obs_mark_taken =
        rig.wait_obs_screen_owner(Entity::Accessory, obs_mark_away, Duration::from_secs(4));

    thread::sleep(Duration::from_millis(60));
    let idr_before_reclaim = rig.vpu_idr_count.load(Ordering::SeqCst);
    inject_button_tap(
        &mut rig.injector,
        &mut rig.events,
        CarKey::Favorites,
        4_000,
        4_020,
        12,
    );
    let _ = rig.wait_obs_screen_owner(Entity::Controller, obs_mark_taken, Duration::from_secs(4));
    let idr2_dl = Instant::now() + Duration::from_secs(4);
    while Instant::now() < idr2_dl && rig.vpu_idr_count.load(Ordering::SeqCst) <= idr_before_reclaim
    {
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        rig.vpu_idr_count.load(Ordering::SeqCst) > idr_before_reclaim,
        "expected fresh H.264 IDR on --vpu-sock after Take(Controller) + RequestKeyframe"
    );
    let gl_post_reveal = wait_file_contains(
        &rig.gl_log_path,
        "UI_SCREEN: Some(Home) -> CarPlay",
        Duration::from_secs(4),
    );
    assert!(
        gl_post_reveal
            .matches("UI_SCREEN: Some(Home) -> CarPlay")
            .count()
            >= 2,
        "expected second Home -> CarPlay transition after Favorites toggle:\n{gl_post_reveal}"
    );
}

fn phase4_reverse_and_acc_shutdown(rig: &mut ThreeProcRig) {
    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Reverse {
            engaged: true,
            source: ReverseSource::Sim,
        }),
        AckStatus::Ok,
        &mut rig.events,
    );
    wait_file_contains(
        &rig.gl_log_path,
        "UI_SCREEN: Some(CarPlay) -> Reverse",
        Duration::from_secs(4),
    );
    assert!(rig.injector.read_state().is_reverse());
    assert!(
        !rig.injector.read_state().is_drm_failover(),
        "Reverse preemption during CarPlay must stay in Guest Kodo Reverse (zero L1 failover)"
    );
    let cam_shm_path = rig.mzd_dir.join(CAM_SHM_FILE);
    let cam_dl = Instant::now() + Duration::from_secs(2);
    while Instant::now() < cam_dl && !cam_shm_path.exists() {
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        cam_shm_path.exists(),
        "expected live camera.shm published by mzd-vm during Reverse"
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
    wait_file_contains(
        &rig.gl_log_path,
        "UI_SCREEN: Some(Reverse) -> CarPlay",
        Duration::from_secs(4),
    );
    assert!(!rig.injector.read_state().is_reverse());
    assert!(!rig.injector.read_state().is_drm_failover());

    send_cmd_expect_ack(
        &mut rig.injector,
        HalCommand::SimInject(SimInject::Acc {
            on: false,
            ignition: IgnitionState::Off,
        }),
        AckStatus::Ok,
        &mut rig.events,
    );
    let exit_dl = Instant::now() + Duration::from_secs(4);
    let mut gl_status = None;
    let gl_guard = rig.gl_guard.as_mut().expect("greenlightd guard active");
    while Instant::now() < exit_dl {
        if let Ok(Some(st)) = gl_guard.child.try_wait() {
            gl_status = Some(st);
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        gl_status.is_some_and(|s| s.success()),
        "greenlightd --exit-on-shutdown did not exit 0 on ACC-Off: {gl_status:?}\n{}",
        fs::read_to_string(&rig.gl_log_path).unwrap_or_default()
    );
    wait_file_contains(
        &rig.cprxd_log_path,
        "SESSION_DISCONNECTED",
        Duration::from_secs(3),
    );
}

fn phase4b_script_exit_after_script(vm_bin: &Path, tmp_dir: &Path) {
    let mzd_dir2 = tmp_dir.join("mzd-script");
    let data_dir2 = tmp_dir.join("data-script");
    let script_path = tmp_dir.join("shutdown.script");
    fs::write(
        &script_path,
        "wait-ready 15000\nreverse on\nsleep 150\nreverse off\nsleep 150\nacc off\n",
    )
    .expect("write mzd-vm script");
    let out = Command::new(vm_bin)
        .args(["run", "--run-dir"])
        .arg(&mzd_dir2)
        .arg("--data-dir")
        .arg(&data_dir2)
        .args(["--guest-id", "greenlight", "--script"])
        .arg(&script_path)
        .args(["--exit-after-script", "--"])
        .arg(env!("CARGO_BIN_EXE_greenlightd"))
        .args(["--cmu", "--exit-on-shutdown"])
        .env("CPRX_RUN_DIR", tmp_dir.join("cprxd-unused"))
        .output()
        .expect("run mzd-vm --script --exit-after-script");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("MZD_VM_OK:"),
        "expected mzd-vm --exit-after-script exit 0 + MZD_VM_OK:\nstatus={:?}\nstdout={stdout}\nstderr={stderr}",
        out.status
    );
}

pub fn run() {
    let required = require_real_3proc_test();
    let vm_bin = match find_mzd_vm_bin() {
        Some((p, _)) => p,
        None if required => panic!(
            "MZD_REQUIRE_REAL_3PROC_TEST=1 set, but mzd-vm binary not found ($MZD_VM_BIN, PATH, or sibling mzd-kit)"
        ),
        None => {
            eprintln!("skipping 3-process loopback test (mzd-vm binary absent)");
            return;
        }
    };
    let cprxd_bin = match find_cprxd_sim_bin() {
        Some((p, _)) => p,
        None if required => panic!(
            "MZD_REQUIRE_REAL_3PROC_TEST=1 set, but cprxd binary not found ($CPRXD_SIM_BIN, PATH, or sibling cprxd)"
        ),
        None => {
            eprintln!("skipping 3-process loopback test (cprxd binary absent)");
            return;
        }
    };

    let mut rig = ThreeProcRig::spawn(vm_bin, &cprxd_bin);
    phase1_prewake_and_acc_on(&mut rig);
    phase2_carplay_attach_and_hid(&mut rig);
    phase2b_clock_sync(&mut rig);
    phase2c_gnss_to_carplay_location(&mut rig);
    phase2d_vehicle_warnings_and_tpms(&mut rig);
    phase2e_audio_output_ready_toggle(&mut rig);
    phase3_favorites_hot_toggle(&mut rig);
    phase4_reverse_and_acc_shutdown(&mut rig);
    rig.shutdown_processes();
    phase4b_script_exit_after_script(&rig.vm_bin, rig._tmp.path());
}
