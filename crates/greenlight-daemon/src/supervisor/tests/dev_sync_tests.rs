// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end tests for Layer-2 Developer Sync (`DevSyncController`): Quiet Kodo Companion QR
//! setup, multi-slot Wi-Fi STA uploads (`wlan0` pause/resume + `wlan1` zero-AP-interruption),
//! `DiagQueue` sweep, Layer-1 `CmdPowerHold` / `PowerPhase::PowerHold` lifecycle, ACC-ON &
//! `LowVoltage` cancel, `dev-diag-ram` marker hygiene, and ADB-style OpenSSH key/CA approval.

use crate::supervisor::dev_sync::env::{DevSyncEnv, sync_dev_diag_ram_marker};
use crate::supervisor::dev_sync::{
    DevSyncAction, DevSyncController, DevSyncOutputs, DevSyncVehicleCtx, StorageTarget,
    VehicleInterlock,
};
use greenlight_kodo::state::{
    DevLiveSshState, DevQrPhase, DevUploadState, KodoInput, SshAuthDecision as KodoSshAuthDecision,
};
use greenlight_sync::{
    DevSyncConfig, DiagQueue, DiagQueueConfig, DiagQueueGate, Ed25519SigningKey, LogBundleError,
    LogBundleSources, LogUploader, MockLogUploader, MockWifiPlatform, SavedWifiNetwork,
    StaFirewallPolicy, StaLease, UploadReceipt, UploadUrlPolicy, WifiAuth, WifiConnectMode,
    WifiError, WifiOp, WifiPlatform, base64_encode, evaluate_ssh_auth,
    format_ssh_sha256_fingerprint, parse_openssh_user_cert,
};
use mzd_protocol::{HalCommand, PowerPhase, ShutdownReason};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/gl-devsync-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parked_running() -> DevSyncVehicleCtx {
    DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: true,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::Running,
    }
}

struct SharedWifiPlatform {
    ops: Arc<Mutex<Vec<WifiOp>>>,
    inner: MockWifiPlatform,
}

impl SharedWifiPlatform {
    fn new(ops: Arc<Mutex<Vec<WifiOp>>>, fail_assoc: bool, lease_ip: &str) -> Self {
        let inner = MockWifiPlatform {
            fail_assoc: fail_assoc.then(|| "mock assoc miss".to_string()),
            lease_ip: Some(lease_ip.to_string()),
            ..MockWifiPlatform::default()
        };
        Self { ops, inner }
    }

    fn flush_ops(&mut self) {
        if !self.inner.ops.is_empty() {
            self.ops.lock().unwrap().append(&mut self.inner.ops);
        }
    }
}

impl WifiPlatform for SharedWifiPlatform {
    fn stop_ap_services(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.stop_ap_services(iface);
        self.flush_ops();
        r
    }

    fn switch_to_managed_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.switch_to_managed_mode(iface);
        self.flush_ops();
        r
    }

    fn apply_sta_firewall_and_drop_ipv6_ra(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.apply_sta_firewall_and_drop_ipv6_ra(iface);
        self.flush_ops();
        r
    }

    fn link_up(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.link_up(iface);
        self.flush_ops();
        r
    }

    fn write_wpa_config(&mut self, path: &Path, content: &str) -> Result<(), WifiError> {
        let r = self.inner.write_wpa_config(path, content);
        self.flush_ops();
        r
    }

    fn start_wpa_supplicant(&mut self, iface: &str, conf_path: &Path) -> Result<(), WifiError> {
        let r = self.inner.start_wpa_supplicant(iface, conf_path);
        self.flush_ops();
        r
    }

    fn wait_sta_associated(&mut self, iface: &str, timeout: Duration) -> Result<(), WifiError> {
        let r = self.inner.wait_sta_associated(iface, timeout);
        self.flush_ops();
        r
    }

    fn acquire_dhcp_v4(&mut self, iface: &str, timeout: Duration) -> Result<StaLease, WifiError> {
        let r = self.inner.acquire_dhcp_v4(iface, timeout);
        self.flush_ops();
        r
    }

    fn stop_sta_services(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.stop_sta_services(iface);
        self.flush_ops();
        r
    }

    fn remove_wpa_config(&mut self, path: &Path) -> Result<(), WifiError> {
        let r = self.inner.remove_wpa_config(path);
        self.flush_ops();
        r
    }

    fn clear_sta_firewall(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.clear_sta_firewall(iface);
        self.flush_ops();
        r
    }

    fn link_down(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.link_down(iface);
        self.flush_ops();
        r
    }

    fn restore_ap_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        let r = self.inner.restore_ap_mode(iface);
        self.flush_ops();
        r
    }

    fn set_firewall_policy(&mut self, policy: StaFirewallPolicy) {
        self.inner.set_firewall_policy(policy);
    }

    fn set_ssh_inbound(&mut self, iface: &str, port: Option<u16>) -> Result<(), WifiError> {
        let r = self.inner.set_ssh_inbound(iface, port);
        self.flush_ops();
        r
    }
}

struct SharedUploader {
    uploaded: Arc<Mutex<Vec<(String, String, usize)>>>,
    cancel: Arc<AtomicBool>,
    wait_for_cancel: bool,
    inner: MockLogUploader,
}

impl LogUploader for SharedUploader {
    fn upload_bundle(
        &mut self,
        base_url: &str,
        filename: &str,
        gz_bytes: &[u8],
        bearer_token: Option<&str>,
    ) -> Result<UploadReceipt, LogBundleError> {
        if self.wait_for_cancel {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if self.cancel.load(Ordering::Acquire) {
                    return Err(LogBundleError::Cancelled);
                }
                thread::sleep(Duration::from_millis(5));
            }
            return Err(LogBundleError::Upload(
                "timed out waiting for cancel".into(),
            ));
        }
        let res = self
            .inner
            .upload_bundle(base_url, filename, gz_bytes, bearer_token)?;
        self.uploaded.lock().unwrap().push((
            base_url.to_string(),
            filename.to_string(),
            gz_bytes.len(),
        ));
        Ok(res)
    }
}

struct TestHarness {
    _root: TempDirGuard,
    wifi_ops: Arc<Mutex<Vec<WifiOp>>>,
    uploads: Arc<Mutex<Vec<(String, String, usize)>>>,
    env: DevSyncEnv,
    state_dir: PathBuf,
}

impl TestHarness {
    fn new(tag: &str, ifaces: Vec<String>, fail_assoc: bool, wait_for_cancel: bool) -> Self {
        let root = TempDirGuard::new(tag);
        let state_dir = root.path().join("state");
        let tmp_logs = root.path().join("tmp-logs");
        let guest_logs = root.path().join("guest-logs");
        let shutdown_tail = root.path().join("last-shutdown");
        let diag_queue_dir = root.path().join("diag-queue");
        let sys_dir = root.path().join("system");
        let ssh_runtime_dir = root.path().join("ssh-run");
        let ssh_sock_dir = root.path().join("ssh-sock");
        for d in [
            &state_dir,
            &tmp_logs,
            &guest_logs,
            &shutdown_tail,
            &diag_queue_dir,
            &sys_dir,
            &ssh_runtime_dir,
            &ssh_sock_dir,
        ] {
            fs::create_dir_all(d).expect("mkdir");
        }
        fs::write(tmp_logs.join("mzdd.log"), b"mzdd ok\n").unwrap();
        fs::write(tmp_logs.join("cprxd.log"), b"cprxd ok\n").unwrap();

        let hostapd_conf = root.path().join("hostapd.conf");
        fs::write(&hostapd_conf, "interface=wlan0\nssid=Mazda3-Test-AP\n").unwrap();

        let fake_sshd = root.path().join("fake-sshd.sh");
        fs::write(&fake_sshd, "#!/bin/sh\nsleep 30\n").unwrap();
        fs::set_permissions(&fake_sshd, fs::Permissions::from_mode(0o755)).unwrap();

        let wifi_ops = Arc::new(Mutex::new(Vec::new()));
        let uploads = Arc::new(Mutex::new(Vec::new()));
        let ops_c = Arc::clone(&wifi_ops);
        let ups_c = Arc::clone(&uploads);

        let log_sources = LogBundleSources {
            tmp_dir: tmp_logs,
            guest_logs_dir: guest_logs,
            shutdown_tail_dir: shutdown_tail,
            run_live_commands: false,
            ..LogBundleSources::default()
        };

        let env = DevSyncEnv {
            setup_bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ap_iface: "wlan0".to_string(),
            hostapd_conf_path: hostapd_conf,
            dev_diag_ram_marker: sys_dir.join("dev-diag-ram"),
            diag_queue_dir,
            ssh_runtime_dir,
            ssh_auth_sock_path: ssh_sock_dir.join("ssh-auth.sock"),
            sshd_bin: fake_sshd,
            auth_command_bin: PathBuf::from("/usr/bin/greenlightd"),
            ssh_port: 2222,
            wpa_conf_path: root.path().join("sta-wpa.conf"),
            ca_bundle_path: root.path().join("ca.pem"),
            upload_url_policy: UploadUrlPolicy::AllowLoopbackForTests,
            os_version: "2.0.0-test".to_string(),
            post_drive_budget: Duration::from_secs(10),
            pre_pause_ap_delay: Duration::ZERO,
            assoc_timeout: Duration::from_secs(2),
            dhcp_timeout: Duration::from_secs(2),
            log_sources_override: Some(log_sources),
            wifi_scanner: None,
            wifi_platform_factory: Arc::new(move || {
                Box::new(SharedWifiPlatform::new(
                    Arc::clone(&ops_c),
                    fail_assoc,
                    "192.168.50.42",
                ))
            }),
            uploader_factory: Arc::new(move |_cfg, _env, _timeout, cancel| {
                Box::new(SharedUploader {
                    uploaded: Arc::clone(&ups_c),
                    cancel,
                    wait_for_cancel,
                    inner: MockLogUploader::default(),
                })
            }),
            iface_detector: Arc::new(move || ifaces.clone()),
            p4_writable_check: Arc::new(|_| true),
        };

        Self {
            _root: root,
            wifi_ops,
            uploads,
            env,
            state_dir,
        }
    }

    fn save_config(&self, cfg: &DevSyncConfig) {
        cfg.save_to_dir(&self.state_dir)
            .expect("save dev-sync.json");
    }

    fn build_controller(&self) -> DevSyncController {
        DevSyncController::with_env(self.state_dir.clone(), self.env.clone())
    }
}

fn slot_wpa(id: &str, ssid: &str, mode: WifiConnectMode) -> SavedWifiNetwork {
    SavedWifiNetwork {
        id: id.to_string(),
        ssid: ssid.to_string(),
        mode,
        auth: WifiAuth::WpaPsk {
            psk: "CorrectHorseBatteryStaple!".to_string(),
        },
    }
}

fn poll_until(
    ctrl: &mut DevSyncController,
    vctx: DevSyncVehicleCtx,
    timeout: Duration,
    mut pred: impl FnMut(&DevSyncController, &DevSyncOutputs) -> bool,
) -> (Vec<KodoInput>, Vec<HalCommand>, bool) {
    let deadline = Instant::now() + timeout;
    let mut all_kodo = Vec::new();
    let mut all_hal = Vec::new();
    let mut disc = false;
    while Instant::now() < deadline {
        let out = ctrl.poll(vctx, Instant::now());
        let matched = pred(ctrl, &out);
        disc |= out.disconnect_carplay;
        all_kodo.extend(out.kodo_inputs);
        all_hal.extend(out.hal_cmds);
        if matched {
            return (all_kodo, all_hal, disc);
        }
        thread::sleep(Duration::from_millis(10));
    }
    (all_kodo, all_hal, disc)
}

fn http_raw(addr: SocketAddr, req: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect companion http");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    let _ = stream.read_to_string(&mut resp);
    resp
}

fn parse_cookie_from_response(resp: &str) -> String {
    for line in resp.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("set-cookie:") {
            let val = line.split_once(':').unwrap().1.trim();
            return val.split(';').next().unwrap().trim().to_string();
        }
    }
    panic!("missing Set-Cookie header in response: {resp}");
}

fn extract_json_body(resp: &str) -> serde_json::Value {
    let (_, body) = resp.split_once("\r\n\r\n").expect("http header/body sep");
    serde_json::from_str(body).expect("parse companion JSON")
}

fn ssh_wire_string(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

fn build_test_ed25519_cert_blob(
    ca: &Ed25519SigningKey,
    subject: &Ed25519SigningKey,
) -> (Vec<u8>, Vec<u8>) {
    let mut subj_blob = Vec::new();
    ssh_wire_string(&mut subj_blob, b"ssh-ed25519");
    ssh_wire_string(&mut subj_blob, &subject.public_key().0);

    let mut ca_blob = Vec::new();
    ssh_wire_string(&mut ca_blob, b"ssh-ed25519");
    ssh_wire_string(&mut ca_blob, &ca.public_key().0);

    let mut principals = Vec::new();
    ssh_wire_string(&mut principals, b"root");

    let mut cert = Vec::new();
    ssh_wire_string(&mut cert, b"ssh-ed25519-cert-v01@openssh.com");
    ssh_wire_string(&mut cert, &[0x42u8; 32]);
    ssh_wire_string(&mut cert, &subject.public_key().0);
    cert.extend_from_slice(&1u64.to_be_bytes());
    cert.extend_from_slice(&1u32.to_be_bytes()); // SSH_CERT_TYPE_USER
    ssh_wire_string(&mut cert, b"dev-laptop");
    ssh_wire_string(&mut cert, &principals);
    cert.extend_from_slice(&0u64.to_be_bytes());
    cert.extend_from_slice(&u64::MAX.to_be_bytes());
    ssh_wire_string(&mut cert, &[]);
    ssh_wire_string(&mut cert, &[]);
    ssh_wire_string(&mut cert, &[]);
    ssh_wire_string(&mut cert, &ca_blob);

    let sig = ca.sign(&cert);
    let mut sig_blob = Vec::new();
    ssh_wire_string(&mut sig_blob, b"ssh-ed25519");
    ssh_wire_string(&mut sig_blob, &sig.0);
    ssh_wire_string(&mut cert, &sig_blob);
    (cert, subj_blob)
}

#[test]
fn dev_diag_ram_marker_create_noop_remove_and_reject_symlink() {
    let dir = TempDirGuard::new("marker");
    let marker = dir.path().join("system/dev-diag-ram");

    assert_eq!(sync_dev_diag_ram_marker(&marker, true), Ok(true));
    assert!(marker.is_file());
    assert_eq!(sync_dev_diag_ram_marker(&marker, true), Ok(false));

    assert_eq!(sync_dev_diag_ram_marker(&marker, false), Ok(true));
    assert!(!marker.exists());
    assert_eq!(sync_dev_diag_ram_marker(&marker, false), Ok(false));

    let decoy = dir.path().join("decoy");
    fs::write(&decoy, b"keep").unwrap();
    symlink(&decoy, &marker).unwrap();
    assert!(sync_dev_diag_ram_marker(&marker, true).is_err());
    assert!(sync_dev_diag_ram_marker(&marker, false).is_err());
    assert!(decoy.is_file());

    let unreachable = dir.path().join("missing-a/missing-b/dev-diag-ram");
    assert!(sync_dev_diag_ram_marker(&unreachable, true).is_err());
}

#[test]
fn qr_companion_end_to_end_setup_save_and_interlock_teardown() {
    let h = TestHarness::new("qr-e2e", vec!["wlan0".into()], false, false);
    let mut ctrl = h.build_controller();
    let vctx = parked_running();

    let start_out = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    assert!(ctrl.is_qr_running());
    let setup_url = ctrl.setup_url().expect("setup_url active");
    let waiting = start_out.kodo_inputs.iter().find_map(|ki| match ki {
        KodoInput::DevWifiSetupUpdate(u) => Some(*u),
        _ => None,
    });
    let waiting = waiting.expect("DevWifiSetupUpdate Waiting");
    assert_eq!(waiting.phase, DevQrPhase::Waiting);
    assert_eq!(waiting.ap_ssid.as_str(), "Mazda3-Test-AP");
    assert_eq!(waiting.url.as_str(), setup_url.as_str());
    assert_eq!(waiting.short_code.len(), 8);

    // Parse bound localhost port + token and exchange GET /<TOKEN> -> 302 / + cookie.
    let rest = setup_url.strip_prefix("HTTP://").unwrap();
    let (hp, token) = rest.split_once('/').unwrap();
    let addr: SocketAddr = hp.parse().unwrap();
    let exch = http_raw(
        addr,
        &format!("GET /{token} HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
    );
    assert!(exch.starts_with("HTTP/1.1 302"));
    let cookie = parse_cookie_from_response(&exch);

    let (kodo_evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevWifiSetupUpdate(u) if u.phase == DevQrPhase::PageOpened
            )
        })
    });
    assert!(kodo_evts.iter().any(|k| matches!(
        k,
        KodoInput::DevWifiSetupUpdate(u) if u.phase == DevQrPhase::PageOpened
    )));

    // Fetch CSRF token and save an AutoOnPark slot via Companion JSON API.
    let st_resp = http_raw(
        addr,
        &format!(
            "GET /api/state HTTP/1.1\r\nHost: {hp}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        ),
    );
    let st_json = extract_json_body(&st_resp);
    let csrf = st_json["csrf_token"].as_str().unwrap();

    let net_body = serde_json::json!({
        "id": "slot-1",
        "ssid": "HomeFiber",
        "mode": "auto_on_park",
        "auth_type": "wpa_psk",
        "psk": "SuperSecretHomePass123"
    })
    .to_string();
    let post_resp = http_raw(
        addr,
        &format!(
            "POST /api/networks HTTP/1.1\r\nHost: {hp}\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{net_body}",
            net_body.len()
        ),
    );
    assert!(post_resp.starts_with("HTTP/1.1 200"));

    let (kodo_evts, hal_cmds, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.config().effective_networks().len() == 1
    });
    assert!(kodo_evts.iter().any(|k| matches!(
        k,
        KodoInput::DevSyncConfigSnapshot(s)
            if s.saved_network_count == 1 && s.configured_ssid.as_str() == "HomeFiber"
    )));
    assert!(hal_cmds.contains(&HalCommand::PowerHold { hold: true }));
    assert!(h.env.dev_diag_ram_marker.is_file());

    // Driving / unparked interlock immediately shuts down QR server.
    let mut driving = vctx;
    driving.interlock = VehicleInterlock::Unparked;
    let out = ctrl.poll(driving, Instant::now());
    assert!(!ctrl.is_qr_running());
    assert!(out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevWifiSetupUpdate(u) if u.phase == DevQrPhase::Inactive
    )));
    ctrl.shutdown_all();
}

#[test]
fn manual_upload_uses_on_demand_hotspot_drains_queue_and_dual_radio_wlan1_keeps_ap() {
    // Part A: Single-radio wlan0 with ONLY an OnDemandOnly hotspot + 1 queued bundle.
    let h = TestHarness::new("manual-wlan0", vec!["wlan0".into()], false, false);
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa(
        "slot-1",
        "iPhoneHotspot",
        WifiConnectMode::OnDemandOnly,
    ))
    .unwrap();
    h.save_config(&cfg);

    let queue = DiagQueue::new(DiagQueueConfig {
        queue_dir: h.env.diag_queue_dir.clone(),
        ..DiagQueueConfig::default()
    });
    let gate = DiagQueueGate {
        p4_rw_ready: true,
        live_usb: false,
    };
    queue
        .enqueue(gate, "queued-drive-001.tar.gz", b"\x1f\x8b\x08\x00mock-gz")
        .unwrap();

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    // OnDemandOnly alone must NEVER arm post-drive PowerHold!
    let init_poll = ctrl.poll(vctx, Instant::now());
    assert_eq!(ctrl.last_sent_power_hold(), Some(false));
    assert!(
        !init_poll
            .hal_cmds
            .contains(&HalCommand::PowerHold { hold: true })
    );

    let out = ctrl.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    assert!(out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u) if u.state == DevUploadState::Connecting
    )));

    let (evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        !c.is_upload_running()
    });
    assert!(evts.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u)
            if u.state == DevUploadState::Uploaded && u.queued_drives == 0
    )));
    assert_eq!(h.uploads.lock().unwrap().len(), 2);
    assert!(queue.list_queued().unwrap().is_empty());
    let ops = h.wifi_ops.lock().unwrap();
    assert!(ops.contains(&WifiOp::StopApServices("wlan0".into())));
    assert!(ops.contains(&WifiOp::RestoreApMode("wlan0".into())));
    ctrl.shutdown_all();

    // Part B: Dual-radio wlan1 leaves wlan0 CarPlay AP and Companion QR server untouched!
    let h2 = TestHarness::new(
        "manual-wlan1",
        vec!["wlan0".into(), "wlan1".into()],
        false,
        false,
    );
    h2.save_config(&cfg);
    let mut ctrl2 = h2.build_controller();
    let _ = ctrl2.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    assert!(ctrl2.is_qr_running());

    let _ = ctrl2.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    let _ = poll_until(&mut ctrl2, vctx, Duration::from_secs(3), |c, _| {
        !c.is_upload_running()
    });
    assert!(
        ctrl2.is_qr_running(),
        "wlan1 upload must not close wlan0 QR server"
    );
    let ops2 = h2.wifi_ops.lock().unwrap();
    assert!(ops2.contains(&WifiOp::SwitchToManaged("wlan1".into())));
    assert!(
        !ops2
            .iter()
            .any(|op| matches!(op, WifiOp::StopApServices(_) | WifiOp::RestoreApMode(_)))
    );
    ctrl2.shutdown_all();
}

#[test]
fn post_drive_power_hold_home_upload_forces_wlan0_zero_queue_writes_and_rearms() {
    // Even with wlan1 present, ACC-OFF PowerHold MUST force internal wlan0 (USB hub cuts at 0.41 s).
    let h = TestHarness::new(
        "hold-home",
        vec!["wlan0".into(), "wlan1".into()],
        false,
        false,
    );
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let running = parked_running();
    let p1 = ctrl.poll(running, Instant::now());
    assert_eq!(p1.hal_cmds, vec![HalCommand::PowerHold { hold: true }]);
    // Second poll while Running emits zero redundant CmdPowerHold frames.
    assert!(ctrl.poll(running, Instant::now()).hal_cmds.is_empty());

    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let (evts, cmds, disc) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(3), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(
        disc,
        "PowerHold entry must disconnect CarPlay before pausing AP"
    );
    assert!(cmds.contains(&HalCommand::PowerHold { hold: false }));
    assert!(
        evts.iter()
            .any(|k| matches!(k, KodoInput::DevSyncConfigSnapshot(_)))
    );
    assert_eq!(h.uploads.lock().unwrap().len(), 1);
    assert!(
        h.env.diag_queue().list_queued().unwrap().is_empty(),
        "home upload must stream from RAM with 0 bytes written to diag-queue"
    );
    let ops = h.wifi_ops.lock().unwrap();
    assert!(ops.contains(&WifiOp::StopApServices("wlan0".into())));
    assert!(!ops.contains(&WifiOp::SwitchToManaged("wlan1".into())));
    assert!(
        !ops.contains(&WifiOp::RestoreApMode("wlan0".into())),
        "normal ACC-OFF sleep teardown must not restart hostapd"
    );

    // Next wake / ACC-ON re-arms CmdPowerHold(true).
    let wake_out = ctrl.poll(running, Instant::now());
    assert_eq!(
        wake_out.hal_cmds,
        vec![HalCommand::PowerHold { hold: true }]
    );
    ctrl.shutdown_all();
}

#[test]
fn post_drive_power_hold_away_from_home_enqueues_once_and_skips_on_demand_hotspot() {
    let mut h = TestHarness::new("hold-away", vec!["wlan0".into()], false, false);
    h.env.wifi_scanner = Some(Arc::new(|| {
        vec!["iPhoneHotspot".to_string(), "CoffeeShop".to_string()]
    }));
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    cfg.upsert_network(slot_wpa(
        "slot-2",
        "iPhoneHotspot",
        WifiConnectMode::OnDemandOnly,
    ))
    .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let _ = ctrl.poll(parked_running(), Instant::now());

    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let (_, cmds, _) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(3), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(cmds.contains(&HalCommand::PowerHold { hold: false }));
    assert!(h.uploads.lock().unwrap().is_empty());
    assert_eq!(h.env.diag_queue().list_queued().unwrap().len(), 1);
    assert!(
        h.wifi_ops.lock().unwrap().is_empty(),
        "fast scan miss must not probe OnDemandOnly hotspot or pause AP unnecessarily"
    );
    ctrl.shutdown_all();

    // Also verify association-timeout fallback when scanner is unavailable (tries HomeNet ONLY,
    // NEVER OnDemandOnly iPhoneHotspot, enqueues 1 bundle, releases PowerHold without AP restore).
    let h2 = TestHarness::new("hold-away-assoc-miss", vec!["wlan0".into()], true, false);
    h2.save_config(&cfg);
    let mut ctrl2 = h2.build_controller();
    let _ = ctrl2.poll(parked_running(), Instant::now());
    let (_, cmds2, _) = poll_until(&mut ctrl2, hold_ctx, Duration::from_secs(3), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(cmds2.contains(&HalCommand::PowerHold { hold: false }));
    assert!(h2.uploads.lock().unwrap().is_empty());
    assert_eq!(h2.env.diag_queue().list_queued().unwrap().len(), 1);
    let ops2 = h2.wifi_ops.lock().unwrap();
    let wpa_writes: Vec<&str> = ops2
        .iter()
        .filter_map(|op| match op {
            WifiOp::WriteWpaConfig { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(wpa_writes.len(), 1, "must probe ONLY the 1 AutoOnPark slot");
    assert!(
        !ops2.contains(&WifiOp::RestoreApMode("wlan0".into())),
        "ACC-OFF away-from-home teardown must sleep without restarting AP"
    );
    ctrl2.shutdown_all();
}

#[test]
fn post_drive_power_hold_cancels_promptly_on_acc_on_and_low_voltage_shutdown() {
    // Subtest A: ACC returns ON mid-hold -> cancels upload in < 250 ms and restores wlan0 AP!
    let h = TestHarness::new("hold-cancel-acc", vec!["wlan0".into()], false, true);
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let running = parked_running();
    let _ = ctrl.poll(running, Instant::now());

    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let _ = ctrl.poll(hold_ctx, Instant::now());
    assert!(ctrl.is_upload_running());
    thread::sleep(Duration::from_millis(40));

    let t0 = Instant::now();
    let wake_out = ctrl.poll(running, Instant::now());
    assert!(!ctrl.is_upload_running());
    assert!(
        wake_out
            .hal_cmds
            .contains(&HalCommand::PowerHold { hold: true })
    );
    ctrl.shutdown_all();
    assert!(t0.elapsed() < Duration::from_millis(500));
    assert!(
        h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into()))
    );

    // Subtest B: LowVoltage ShutdownRequested cancels upload cleanly without restoring AP.
    let h2 = TestHarness::new("hold-cancel-lv", vec!["wlan0".into()], false, true);
    h2.save_config(&cfg);
    let mut ctrl2 = h2.build_controller();
    let _ = ctrl2.poll(running, Instant::now());
    let _ = ctrl2.poll(hold_ctx, Instant::now());
    assert!(ctrl2.is_upload_running());
    thread::sleep(Duration::from_millis(40));

    let t1 = Instant::now();
    ctrl2.on_shutdown_requested(ShutdownReason::LowVoltage);
    assert!(t1.elapsed() < Duration::from_millis(250));
    ctrl2.shutdown_all();
    assert!(
        !h2.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into()))
    );
    assert!(h2.env.diag_queue().list_queued().unwrap().is_empty());
}

#[test]
fn live_ssh_debug_adb_auth_plain_key_ca_trust_and_driving_teardown() {
    let h = TestHarness::new("live-ssh", vec!["wlan0".into()], false, false);
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.upsert_network(slot_wpa("slot-1", "HomeLab", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let start_out = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        vctx,
        Instant::now(),
    );
    assert!(start_out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Connecting
    )));

    let (evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    assert!(evts.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u)
            if u.state == DevLiveSshState::Active && u.ip_addr.as_str() == "192.168.50.42"
    )));
    assert!(h.wifi_ops.lock().unwrap().contains(&WifiOp::SetSshInbound {
        iface: "wlan0".into(),
        port: Some(2222),
    }));

    // 1. Plain Ed25519 key ADB approval -> AlwaysAllow persists key & authorizes helper.
    assert_adb_plain_key_approval(&h, &mut ctrl, vctx);

    // 2. OpenSSH User Cert ADB approval -> Kodo AlwaysAllow translates to TrustCa!
    assert_adb_ca_cert_approval(&h, &mut ctrl, vctx);

    // 3. Shifting into Reverse tears down Live SSH immediately and restores AP!
    let mut rev_ctx = vctx;
    rev_ctx.interlock = VehicleInterlock::Reverse;
    let rev_out = ctrl.poll(rev_ctx, Instant::now());
    assert!(!ctrl.is_live_ssh_running());
    assert!(rev_out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Off
    )));
    ctrl.shutdown_all();
    let ops = h.wifi_ops.lock().unwrap();
    assert!(ops.contains(&WifiOp::SetSshInbound {
        iface: "wlan0".into(),
        port: None,
    }));
    assert!(ops.contains(&WifiOp::RestoreApMode("wlan0".into())));
    assert!(!h.env.ssh_auth_sock_path.exists());
}

fn assert_adb_plain_key_approval(
    h: &TestHarness,
    ctrl: &mut DevSyncController,
    vctx: DevSyncVehicleCtx,
) {
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        vctx,
        Instant::now(),
    );
    thread::sleep(Duration::from_millis(40));

    let key = Ed25519SigningKey::from_seed([0x11; 32]);
    let mut key_blob = Vec::new();
    ssh_wire_string(&mut key_blob, b"ssh-ed25519");
    ssh_wire_string(&mut key_blob, &key.public_key().0);
    let key_b64 = base64_encode(&key_blob);
    let key_fp = format_ssh_sha256_fingerprint(&key_blob);

    let sock1 = h.env.ssh_auth_sock_path.clone();
    let state1 = h.state_dir.clone();
    let b64_c = key_b64.clone();
    let fp_c = key_fp.clone();
    let helper1 = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &b64_c,
            &fp_c,
            &state1,
            &sock1,
            Duration::from_secs(3),
        )
    });

    let (prompt_evts, _, _) = poll_until(ctrl, vctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs
            .iter()
            .any(|k| matches!(k, KodoInput::DevSshAuthPrompt { .. }))
    });
    let req_id_1 = prompt_evts
        .iter()
        .find_map(|k| match k {
            KodoInput::DevSshAuthPrompt {
                request_id,
                is_ca_cert,
                fingerprint,
                ..
            } => {
                assert!(!*is_ca_cert);
                assert_eq!(fingerprint.as_str(), key_fp.as_str());
                Some(*request_id)
            }
            _ => None,
        })
        .expect("plain key auth prompt");

    let _ = ctrl.handle_action(
        DevSyncAction::RespondDevSshAuth {
            request_id: req_id_1,
            decision: KodoSshAuthDecision::AlwaysAllow,
        },
        vctx,
        Instant::now(),
    );
    let auth_line_1 = helper1.join().unwrap().expect("helper allowed plain key");
    assert_eq!(auth_line_1, format!("ssh-ed25519 {key_b64}"));

    let _ = poll_until(ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.config().ssh_authorized_keys.len() == 1
    });
    assert_eq!(ctrl.config().ssh_authorized_keys.len(), 1);
}

fn assert_adb_ca_cert_approval(
    h: &TestHarness,
    ctrl: &mut DevSyncController,
    vctx: DevSyncVehicleCtx,
) {
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        vctx,
        Instant::now(),
    );
    thread::sleep(Duration::from_millis(40));

    let ca_key = Ed25519SigningKey::from_seed([0x22; 32]);
    let subj_key = Ed25519SigningKey::from_seed([0x33; 32]);
    let (cert_blob, subj_blob) = build_test_ed25519_cert_blob(&ca_key, &subj_key);
    let cert_b64 = base64_encode(&cert_blob);
    let subj_fp = format_ssh_sha256_fingerprint(&subj_blob);
    let parsed_cert =
        parse_openssh_user_cert("ssh-ed25519-cert-v01@openssh.com", &cert_blob).unwrap();

    let sock2 = h.env.ssh_auth_sock_path.clone();
    let state2 = h.state_dir.clone();
    let cert_b64_c = cert_b64.clone();
    let subj_fp_c = subj_fp.clone();
    let helper2 = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert_b64_c,
            &subj_fp_c,
            &state2,
            &sock2,
            Duration::from_secs(3),
        )
    });

    let (ca_prompt_evts, _, _) = poll_until(ctrl, vctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs
            .iter()
            .any(|k| matches!(k, KodoInput::DevSshAuthPrompt { .. }))
    });
    let req_id_2 = ca_prompt_evts
        .iter()
        .find_map(|k| match k {
            KodoInput::DevSshAuthPrompt {
                request_id,
                is_ca_cert,
                fingerprint,
                principal_hint,
                ..
            } => {
                assert!(*is_ca_cert);
                assert_eq!(fingerprint.as_str(), parsed_cert.ca_fingerprint.as_str());
                assert!(principal_hint.as_str().contains("dev-laptop"));
                Some(*request_id)
            }
            _ => None,
        })
        .expect("CA cert auth prompt");

    let _ = ctrl.handle_action(
        DevSyncAction::RespondDevSshAuth {
            request_id: req_id_2,
            decision: KodoSshAuthDecision::AlwaysAllow,
        },
        vctx,
        Instant::now(),
    );
    let auth_line_2 = helper2.join().unwrap().expect("helper trusted CA");
    assert!(auth_line_2.starts_with("cert-authority,principals=\"root\" ssh-ed25519 "));

    let _ = poll_until(ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.config().ssh_trusted_user_ca_keys.len() == 1
    });
    assert_eq!(ctrl.config().ssh_trusted_user_ca_keys.len(), 1);
}

#[test]
fn toggles_and_forget_wifi_persist_and_sync_power_hold_and_diag_marker() {
    let h = TestHarness::new("toggles-forget", vec!["wlan0".into()], false, false);
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let p0 = ctrl.poll(vctx, Instant::now());
    assert!(p0.hal_cmds.contains(&HalCommand::PowerHold { hold: true }));
    assert!(h.env.dev_diag_ram_marker.is_file());

    // Turning Share Diagnostics OFF removes dev-diag-ram & disarms CmdPowerHold.
    let off = ctrl.handle_action(
        DevSyncAction::SetDevAutoUploadLogs { enabled: false },
        vctx,
        Instant::now(),
    );
    assert!(
        off.hal_cmds
            .contains(&HalCommand::PowerHold { hold: false })
    );
    assert!(!h.env.dev_diag_ram_marker.exists());

    // Re-enabling Developer Mode re-arms dev-diag-ram (even while Share Diagnostics is OFF).
    let _ = ctrl.handle_action(
        DevSyncAction::SetDeveloperMode { enabled: true },
        vctx,
        Instant::now(),
    );
    assert!(h.env.dev_diag_ram_marker.is_file());

    // Forget Saved Wi-Fi clears networks & persists cleanly.
    let forgot = ctrl.handle_action(DevSyncAction::ForgetDevHomeWifi, vctx, Instant::now());
    assert!(forgot.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevSyncConfigSnapshot(s) if s.saved_network_count == 0 && s.trusted_ssh_count == 0
    )));
    let reloaded = DevSyncConfig::load_from_dir(&h.state_dir).unwrap().unwrap();
    assert!(reloaded.effective_networks().is_empty());
    assert!(reloaded.developer_mode_enabled);
    assert!(!reloaded.share_diagnostics);
    ctrl.shutdown_all();
}
