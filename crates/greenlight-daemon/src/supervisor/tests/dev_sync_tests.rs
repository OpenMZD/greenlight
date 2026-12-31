// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end tests for Layer-2 Developer Sync (`DevSyncController`): Quiet Kodo Companion QR
//! setup, multi-slot Wi-Fi STA uploads (`wlan0` pause/resume + `wlan1` zero-AP-interruption),
//! `DiagQueue` sweep, Layer-1 `CmdPowerHold` / `PowerPhase::PowerHold` lifecycle, ACC-ON &
//! `LowVoltage` cancel, `dev-diag-ram` marker hygiene, and ADB-style OpenSSH key/CA approval.

use crate::supervisor::dev_sync::env::{DevSyncEnv, sync_dev_diag_ram_marker};
use crate::supervisor::dev_sync::net_ifaces::{
    Eth0DhcpSupervisor, Eth0PollAction, Eth0PollCtx, format_reachable_ssh_ips, has_eth0_ipv4,
};
use crate::supervisor::dev_sync::{
    AuxWlan1Tag, DevSyncAction, DevSyncController, DevSyncOutputs, DevSyncVehicleCtx,
    PostDriveHoldState, StorageTarget, VehicleInterlock, Wlan0RadioTag,
};
use greenlight_kodo::state::{
    DevLiveSshState, DevQrPhase, DevUploadState, HardKey, KodoAction, KodoEngine, KodoInput,
    ManualUploadTransport, Screen, SettingCategoryId, SettingRowId,
    SshAuthDecision as KodoSshAuthDecision,
};
use greenlight_sync::{
    DevSyncConfig, DiagQueue, DiagQueueConfig, DiagQueueGate, Ed25519SigningKey, LogBundleError,
    LogBundleSources, LogUploader, MockLogUploader, MockWifiPlatform, SavedWifiNetwork,
    StaFirewallPolicy, StaLease, UploadReceipt, UploadUrlPolicy, WifiAuth, WifiConnectMode,
    WifiError, WifiOp, WifiPlatform, authorized_keys_path, base64_encode,
    count_authorized_keys_file, count_authorized_keys_in_dir, evaluate_ssh_auth,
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

#[derive(Clone, Copy, Default)]
struct MockWifiBehavior {
    fail_assoc: bool,
    block_assoc_until_cancel: bool,
    block_dhcp_until_cancel: bool,
    stop_sta_delay_ms: u64,
    restore_ap_delay_ms: u64,
}

struct SharedWifiPlatform {
    ops: Arc<Mutex<Vec<WifiOp>>>,
    cancel: Arc<AtomicBool>,
    behavior: MockWifiBehavior,
    inner: MockWifiPlatform,
}

impl SharedWifiPlatform {
    fn new(
        ops: Arc<Mutex<Vec<WifiOp>>>,
        cancel: Arc<AtomicBool>,
        behavior: MockWifiBehavior,
        lease_ip: &str,
    ) -> Self {
        let inner = MockWifiPlatform {
            fail_assoc: behavior.fail_assoc.then(|| "mock assoc miss".to_string()),
            lease_ip: Some(lease_ip.to_string()),
            ..MockWifiPlatform::default()
        };
        Self {
            ops,
            cancel,
            behavior,
            inner,
        }
    }

    fn flush_ops(&mut self) {
        if !self.inner.ops.is_empty() {
            self.ops.lock().unwrap().append(&mut self.inner.ops);
        }
    }

    fn wait_until_cancelled(&self, timeout: Duration, dhcp: bool) -> Result<(), WifiError> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.cancel.load(Ordering::Acquire) {
                return Err(if dhcp {
                    WifiError::DhcpFailed("cancelled".to_string())
                } else {
                    WifiError::AssociationTimeout("cancelled".to_string())
                });
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(if dhcp {
            WifiError::DhcpFailed("timed out without cancel".to_string())
        } else {
            WifiError::AssociationTimeout("timed out without cancel".to_string())
        })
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
        if self.behavior.block_assoc_until_cancel {
            self.ops
                .lock()
                .unwrap()
                .push(WifiOp::WaitAssociated(iface.to_string()));
            return self.wait_until_cancelled(timeout, false);
        }
        let r = self.inner.wait_sta_associated(iface, timeout);
        self.flush_ops();
        r
    }

    fn acquire_dhcp_v4(&mut self, iface: &str, timeout: Duration) -> Result<StaLease, WifiError> {
        if self.behavior.block_dhcp_until_cancel {
            self.ops
                .lock()
                .unwrap()
                .push(WifiOp::AcquireDhcpV4(iface.to_string()));
            self.wait_until_cancelled(timeout, true)?;
        }
        let r = self.inner.acquire_dhcp_v4(iface, timeout);
        self.flush_ops();
        r
    }

    fn stop_sta_services(&mut self, iface: &str) -> Result<(), WifiError> {
        if self.behavior.stop_sta_delay_ms > 0 {
            thread::sleep(Duration::from_millis(self.behavior.stop_sta_delay_ms));
        }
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
        if self.behavior.restore_ap_delay_ms > 0 {
            thread::sleep(Duration::from_millis(self.behavior.restore_ap_delay_ms));
        }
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
        Self::with_wifi_behavior(
            tag,
            ifaces,
            MockWifiBehavior {
                fail_assoc,
                ..MockWifiBehavior::default()
            },
            wait_for_cancel,
        )
    }

    fn with_wifi_behavior(
        tag: &str,
        ifaces: Vec<String>,
        wifi_behavior: MockWifiBehavior,
        wait_for_cancel: bool,
    ) -> Self {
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
        fs::write(&fake_sshd, "#!/bin/sh\nexec sleep 30\n").unwrap();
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

        let mzd_persist_dir = root.path().join("mzd-persist");
        fs::create_dir_all(&mzd_persist_dir).unwrap();

        let env = DevSyncEnv {
            setup_bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ap_iface: "wlan0".to_string(),
            hostapd_conf_path: hostapd_conf,
            mzd_persist_dir,
            staged_update_supported: false,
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
            wifi_scan_backend: None,
            sta_wifi_scanner: None,
            wifi_platform_factory: Arc::new(move |cancel| {
                Box::new(SharedWifiPlatform::new(
                    Arc::clone(&ops_c),
                    cancel,
                    wifi_behavior,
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
            net_ipv4_detector: Arc::new(|| {
                vec![("wlan0".to_string(), Ipv4Addr::new(192, 168, 100, 1))]
            }),
            eth0_dhcp_enabled: false,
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
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut expected_total: Option<usize> = None;
    loop {
        if let Some(total) = expected_total
            && raw.len() >= total
        {
            raw.truncate(total);
            break;
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if expected_total.is_none()
                    && let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let head = String::from_utf8_lossy(&raw[..sep]);
                    if let Some(cl) = head.lines().skip(1).find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    }) {
                        expected_total = Some(sep + 4 + cl);
                    }
                }
            }
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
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

    // Direct bookmarkable HTTP://127.0.0.1:<port> with zero tokens/cookies/redirects!
    let hp = setup_url.strip_prefix("HTTP://").unwrap();
    let addr: SocketAddr = hp.parse().unwrap();
    let get_ui = http_raw(
        addr,
        &format!("GET / HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
    );
    assert!(get_ui.starts_with("HTTP/1.1 200"));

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

    // Single-radio wlan0 AP mode always selects concurrent scan0 directly (mzd-kit >= 0.4.6
    // MR-only): Linux exposes `can_scan_wifi: true`, while macOS truthfully reports `false`
    // without an injected backend/scanner.
    let st_resp = http_raw(
        addr,
        &format!("GET /api/state HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
    );
    let st_json = extract_json_body(&st_resp);
    assert_eq!(st_json["can_scan_wifi"], cfg!(target_os = "linux"));
    assert!(st_json.get("csrf_token").is_none());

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
            "POST /api/networks HTTP/1.1\r\nHost: {hp}\r\nOrigin: http://{hp}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{net_body}",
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

    // Closing & re-opening Wi-Fi Setup on the dash works immediately with zero stale session errors.
    let _ = ctrl.handle_action(DevSyncAction::StopDevWifiSetup, vctx, Instant::now());
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        !c.is_qr_running()
    });
    // Wait for draining_qr to reap before re-opening.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
        if ctrl.is_qr_running() {
            break;
        }
        let _ = ctrl.poll(vctx, Instant::now());
        thread::sleep(Duration::from_millis(10));
    }
    assert!(ctrl.is_qr_running());
    let reopened_url = ctrl.setup_url().expect("reopened setup_url");
    let reopened_hp = reopened_url.strip_prefix("HTTP://").unwrap();
    let reopened_addr: SocketAddr = reopened_hp.parse().unwrap();
    let patch = r#"{"auto_download_updates":true}"#;
    let reopen_post = http_raw(
        reopened_addr,
        &format!(
            "POST /api/settings HTTP/1.1\r\nHost: {reopened_hp}\r\nOrigin: http://{reopened_hp}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{patch}",
            patch.len()
        ),
    );
    assert!(reopen_post.starts_with("HTTP/1.1 200"));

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

    // Dual-radio (wlan0 AP + USB wlan1 STA) sets `wifi_scan_iface = Some("wlan1")` so Linux
    // exposes `can_scan_wifi: true`, while macOS truthfully reports `false` without a scanner.
    let h_dual = TestHarness::new(
        "qr-dual-scan",
        vec!["wlan0".into(), "wlan1".into()],
        false,
        false,
    );
    let mut ctrl_dual = h_dual.build_controller();
    let _ = ctrl_dual.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let dual_url = ctrl_dual.setup_url().expect("dual QR running");
    let dual_hp = dual_url.strip_prefix("HTTP://").unwrap();
    let dual_addr: SocketAddr = dual_hp.parse().unwrap();
    let dual_st = extract_json_body(&http_raw(
        dual_addr,
        &format!("GET /api/state HTTP/1.1\r\nHost: {dual_hp}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(dual_st["can_scan_wifi"], cfg!(target_os = "linux"));
    ctrl_dual.shutdown_all();
}

#[test]
fn manual_upload_never_disrupts_wlan0_carplay_and_uses_dedicated_wlan1_when_present() {
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa(
        "slot-1",
        "iPhoneHotspot",
        WifiConnectMode::OnDemandOnly,
    ))
    .unwrap();

    // Part A: Single-radio wlan0 with ONLY an OnDemandOnly hotspot + 1 queued bundle.
    // Manual upload must NEVER tear down wlan0 CarPlay AP or close Companion!
    let h = TestHarness::new("manual-wlan0", vec!["wlan0".into()], false, false);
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
    assert_eq!(
        ctrl.config_snapshot().manual_upload_transport,
        ManualUploadTransport::CompanionRelayOnly
    );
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
        KodoInput::DevUploadStatusUpdate(u)
            if u.state == DevUploadState::Failed
                && u.detail.as_str().contains("Companion")
    )));
    assert!(!ctrl.is_upload_running());
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApIdle);
    assert!(
        h.wifi_ops.lock().unwrap().is_empty(),
        "manual upload on single-radio wlan0 must never stop or touch CarPlay AP"
    );
    assert!(h.uploads.lock().unwrap().is_empty());
    assert_eq!(queue.list_queued().unwrap().len(), 1);
    ctrl.shutdown_all();

    // Part B: Dual-radio wlan1 runs manual upload (using OnDemandOnly hotspot + draining queue)
    // while leaving wlan0 CarPlay AP and Companion QR server completely untouched!
    let h2 = TestHarness::new(
        "manual-wlan1",
        vec!["wlan0".into(), "wlan1".into()],
        false,
        false,
    );
    h2.save_config(&cfg);
    let queue2 = DiagQueue::new(DiagQueueConfig {
        queue_dir: h2.env.diag_queue_dir.clone(),
        ..DiagQueueConfig::default()
    });
    queue2
        .enqueue(gate, "queued-drive-001.tar.gz", b"\x1f\x8b\x08\x00mock-gz")
        .unwrap();

    let mut ctrl2 = h2.build_controller();
    assert_eq!(
        ctrl2.config_snapshot().manual_upload_transport,
        ManualUploadTransport::DedicatedSecondaryWifi
    );
    let _ = ctrl2.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    assert!(ctrl2.is_qr_running());
    let qr_url2 = ctrl2.setup_url().unwrap();
    let qr_hp2 = qr_url2.strip_prefix("HTTP://").unwrap();
    let qr_addr2: SocketAddr = qr_hp2.parse().unwrap();
    let qr_st2 = extract_json_body(&http_raw(
        qr_addr2,
        &format!("GET /api/state HTTP/1.1\r\nHost: {qr_hp2}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(qr_st2["has_dedicated_sta_wifi"], true);

    let out2 = ctrl2.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    assert!(out2.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u) if u.state == DevUploadState::Connecting
    )));
    let (evts2, _, _) = poll_until(&mut ctrl2, vctx, Duration::from_secs(3), |c, _| {
        !c.is_upload_running()
    });
    assert!(evts2.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u)
            if u.state == DevUploadState::Uploaded && u.queued_drives == 0
    )));
    assert_eq!(h2.uploads.lock().unwrap().len(), 2);
    assert!(queue2.list_queued().unwrap().is_empty());
    assert!(
        ctrl2.is_qr_running(),
        "wlan1 upload must not close wlan0 QR server"
    );
    assert_eq!(ctrl2.wlan0_state(), Wlan0RadioTag::ApCompanion);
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
fn companion_lte_relay_never_disrupts_wlan0_ap_and_records_sync_state() {
    // Single-radio wlan0 with ZERO saved Home Wi-Fi networks!
    let h = TestHarness::new("companion-relay-wlan0", vec!["wlan0".into()], false, false);
    let mut ctrl = h.build_controller();
    let vctx = parked_running();

    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert_eq!(
        ctrl.config_snapshot().manual_upload_transport,
        ManualUploadTransport::CompanionRelayOnly
    );
    let url = ctrl.setup_url().expect("Companion running");
    let hp = url.strip_prefix("HTTP://").unwrap();
    let addr: SocketAddr = hp.parse().unwrap();

    let st_single = extract_json_body(&http_raw(
        addr,
        &format!("GET /api/state HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(st_single["has_dedicated_sta_wifi"], false);

    // 1. Fetch relay metadata over CarPlay SoftAP (auto-assigns & persists device_id).
    let meta = extract_json_body(&http_raw(
        addr,
        &format!(
            "POST /api/logs/relay-meta HTTP/1.1\r\nHost: {hp}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ),
    ));
    let dev_id = meta["device_id"].as_str().unwrap().to_string();
    let fname = meta["filename"].as_str().unwrap();
    assert_eq!(
        meta["target_url"].as_str().unwrap(),
        format!(
            "{}{dev_id}/{fname}",
            greenlight_sync::DEFAULT_TELEMETRY_UPLOAD_URL
        )
    );

    // 2. Fetch diagnostic bundle from /api/logs/latest.
    let raw_dl = http_raw(
        addr,
        &format!("GET /api/logs/latest HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
    );
    assert!(raw_dl.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(raw_dl.contains("Content-Type: application/gzip\r\n"));

    // 3. Confirm completion after browser PUT over phone LTE/5G.
    let done = extract_json_body(&http_raw(
        addr,
        &format!(
            "POST /api/logs/relay-complete HTTP/1.1\r\nHost: {hp}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ),
    ));
    assert_eq!(done["ok"], true);

    let (evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevUploadStatusUpdate(u) if u.state == DevUploadState::Uploaded
            )
        })
    });
    assert!(evts.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u)
            if u.state == DevUploadState::Uploaded && u.detail.as_str() == "Sent via Companion"
    )));
    assert_eq!(ctrl.config().device_id.as_deref(), Some(dev_id.as_str()));
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert!(ctrl.is_qr_running());
    assert!(
        h.wifi_ops.lock().unwrap().is_empty(),
        "Companion LTE diagnostics relay must never stop or touch wlan0 CarPlay AP"
    );
    ctrl.shutdown_all();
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
    {
        let ops = h.wifi_ops.lock().unwrap();
        assert!(ops.contains(&WifiOp::StopApServices("wlan0".into())));
        assert!(!ops.contains(&WifiOp::SwitchToManaged("wlan1".into())));
        assert!(
            !ops.contains(&WifiOp::RestoreApMode("wlan0".into())),
            "normal ACC-OFF sleep teardown must not restart hostapd"
        );
    }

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
    let _ = ctrl2.on_shutdown_requested(ShutdownReason::LowVoltage);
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
    let rendered_sshd_conf = fs::read_to_string(h.env.ssh_runtime_dir.join("sshd_config"))
        .expect("sshd_config written while Live SSH active");
    assert!(rendered_sshd_conf.contains("ListenAddress 0.0.0.0"));
    assert!(rendered_sshd_conf.contains(&format!(
        "AuthorizedKeysFile {}\n",
        authorized_keys_path(&h.state_dir).display()
    )));
    assert!(rendered_sshd_conf.contains(&format!("--sock {}", h.env.ssh_auth_sock_path.display())));
    assert!(!rendered_sshd_conf.contains("--state-dir"));
    assert!(!rendered_sshd_conf.contains("TrustedUserCAKeys"));

    // 1. Plain Ed25519 key ADB approval -> AlwaysAllow appends to native authorized_keys & allows helper.
    assert_adb_plain_key_approval(&h, &mut ctrl, vctx);

    // 2. OpenSSH User Cert ADB approval -> Kodo AlwaysAllow translates to TrustCa!
    assert_adb_ca_cert_approval(&h, &mut ctrl, vctx);

    // 3. Shifting into Reverse tears down parked Home Wi-Fi STA immediately and restores AP,
    // while keeping standing all-interface sshd alive because 2 keys/CAs are trusted!
    let mut rev_ctx = vctx;
    rev_ctx.interlock = VehicleInterlock::Reverse;
    let rev_out = ctrl.poll(rev_ctx, Instant::now());
    assert!(!ctrl.is_live_ssh_running());
    assert!(ctrl.is_standing_ssh_running());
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

    let before_count = ctrl.config_snapshot().trusted_ssh_count;
    let sock1 = h.env.ssh_auth_sock_path.clone();
    let b64_c = key_b64.clone();
    let fp_c = key_fp.clone();
    let helper1 = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &b64_c,
            &fp_c,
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

    let expected_count = before_count + 1;
    let _ = poll_until(ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.config_snapshot().trusted_ssh_count == expected_count
    });
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, expected_count);
    let target_file = if vctx.is_live_usb() {
        h.env.ssh_runtime_dir.join("authorized_keys")
    } else {
        authorized_keys_path(&h.state_dir)
    };
    assert!(
        fs::read_to_string(&target_file)
            .unwrap()
            .contains(&format!("ssh-ed25519 {key_b64}\n"))
    );
}

fn assert_adb_ca_cert_approval(
    h: &TestHarness,
    ctrl: &mut DevSyncController,
    vctx: DevSyncVehicleCtx,
) {
    let before_count = ctrl.config_snapshot().trusted_ssh_count;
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
    let cert_b64_c = cert_b64.clone();
    let subj_fp_c = subj_fp.clone();
    let helper2 = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert_b64_c,
            &subj_fp_c,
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

    let expected_count = before_count + 1;
    let _ = poll_until(ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.config_snapshot().trusted_ssh_count == expected_count
    });
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, expected_count);
    let target_file = if vctx.is_live_usb() {
        h.env.ssh_runtime_dir.join("authorized_keys")
    } else {
        authorized_keys_path(&h.state_dir)
    };
    assert!(
        fs::read_to_string(&target_file)
            .unwrap()
            .contains(&format!("{auth_line_2}\n"))
    );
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

#[test]
fn p1_1_wifi_cancel_flag_aborts_blocking_assoc_and_dhcp_promptly() {
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();

    // Case A: Manual upload on dedicated wlan1 blocked in wait_sta_associated -> Unparked cancels
    // in < 250 ms without touching wlan0 CarPlay AP.
    let h_assoc = TestHarness::with_wifi_behavior(
        "p1-1-assoc",
        vec!["wlan0".into(), "wlan1".into()],
        MockWifiBehavior {
            block_assoc_until_cancel: true,
            ..MockWifiBehavior::default()
        },
        false,
    );
    h_assoc.save_config(&cfg);
    let mut ctrl = h_assoc.build_controller();
    let vctx = parked_running();
    let _ = ctrl.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_secs(2) {
        if h_assoc
            .wifi_ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, WifiOp::WaitAssociated(_)))
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let mut unparked = vctx;
    unparked.interlock = VehicleInterlock::Unparked;
    let t0 = Instant::now();
    let _ = ctrl.poll(unparked, Instant::now());
    ctrl.shutdown_all();
    assert!(
        t0.elapsed() < Duration::from_millis(250),
        "blocking assoc must abort via cancel flag, took {:?}",
        t0.elapsed()
    );
    assert!(
        !h_assoc
            .wifi_ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, WifiOp::StopApServices(_) | WifiOp::RestoreApMode(_)))
    );

    // Case B: Live SSH blocked in acquire_dhcp_v4 -> Reverse cancels in < 250 ms.
    let h_dhcp = TestHarness::with_wifi_behavior(
        "p1-1-dhcp",
        vec!["wlan0".into()],
        MockWifiBehavior {
            block_dhcp_until_cancel: true,
            ..MockWifiBehavior::default()
        },
        false,
    );
    h_dhcp.save_config(&cfg);
    let mut ctrl2 = h_dhcp.build_controller();
    let _ = ctrl2.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        vctx,
        Instant::now(),
    );
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_secs(2) {
        if h_dhcp
            .wifi_ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, WifiOp::AcquireDhcpV4(_)))
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let mut rev = vctx;
    rev.interlock = VehicleInterlock::Reverse;
    let t1 = Instant::now();
    let _ = ctrl2.poll(rev, Instant::now());
    ctrl2.shutdown_all();
    assert!(
        t1.elapsed() < Duration::from_millis(250),
        "blocking DHCP must abort via cancel flag, took {:?}",
        t1.elapsed()
    );
    assert!(
        h_dhcp
            .wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into()))
    );

    // Case C: PowerHold blocked in wait_sta_associated -> LowVoltage ShutdownRequested aborts in
    // < 200 ms with ZERO RestoreApMode.
    let h_lv = TestHarness::with_wifi_behavior(
        "p1-1-hold-lv",
        vec!["wlan0".into()],
        MockWifiBehavior {
            block_assoc_until_cancel: true,
            ..MockWifiBehavior::default()
        },
        false,
    );
    h_lv.save_config(&cfg);
    let mut ctrl3 = h_lv.build_controller();
    let _ = ctrl3.poll(vctx, Instant::now());
    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let _ = ctrl3.poll(hold_ctx, Instant::now());
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_secs(2) {
        if h_lv
            .wifi_ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, WifiOp::WaitAssociated(_)))
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let t2 = Instant::now();
    let _ = ctrl3.on_shutdown_requested(ShutdownReason::LowVoltage);
    ctrl3.shutdown_all();
    assert!(t2.elapsed() < Duration::from_millis(250));
    assert!(
        !h_lv
            .wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into()))
    );
}

#[test]
fn p1_2_reverse_defers_power_hold_release_and_skips_ap_restore_during_acc_off() {
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();

    // Subtest A: Reverse mid-PowerHold upload cancels with teardown_for_sleep() (no hostapd
    // restart) and defers PowerHold(false) strictly until Reverse clears!
    let h = TestHarness::new("p1-2-rev-mid", vec!["wlan0".into()], false, true);
    h.save_config(&cfg);
    let mut ctrl = h.build_controller();
    let running = parked_running();
    let _ = ctrl.poll(running, Instant::now());

    let hold_parked = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let _ = ctrl.poll(hold_parked, Instant::now());
    assert!(ctrl.is_upload_running());
    thread::sleep(Duration::from_millis(30));

    let hold_rev = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Reverse,
        ..hold_parked
    };
    let rev_out = ctrl.poll(hold_rev, Instant::now());
    assert!(
        !rev_out
            .hal_cmds
            .contains(&HalCommand::PowerHold { hold: false }),
        "PowerHold(false) must NEVER be sent while Reverse is active"
    );
    // Repeated polls while still in Reverse continue deferring cleanly.
    assert!(ctrl.poll(hold_rev, Instant::now()).hal_cmds.is_empty());

    // Once Reverse disengages, PowerHold(false) releases immediately on the first tick!
    let clear_out = ctrl.poll(hold_parked, Instant::now());
    assert_eq!(
        clear_out.hal_cmds,
        vec![HalCommand::PowerHold { hold: false }]
    );
    ctrl.shutdown_all();
    assert!(
        !h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into())),
        "ACC-OFF Reverse cancel must not restart hostapd"
    );

    // Subtest B: Disarming Share Diagnostics while in Reverse during Running defers
    // PowerHold(false) until Reverse clears.
    let h2 = TestHarness::new("p1-2-rev-disarm", vec!["wlan0".into()], false, false);
    h2.save_config(&cfg);
    let mut ctrl2 = h2.build_controller();
    let _ = ctrl2.poll(running, Instant::now());
    assert_eq!(ctrl2.last_sent_power_hold(), Some(true));

    let mut running_rev = running;
    running_rev.interlock = VehicleInterlock::Reverse;
    let disarm_rev = ctrl2.handle_action(
        DevSyncAction::SetDevAutoUploadLogs { enabled: false },
        running_rev,
        Instant::now(),
    );
    assert!(
        !disarm_rev
            .hal_cmds
            .contains(&HalCommand::PowerHold { hold: false })
    );
    let after_rev = ctrl2.poll(running, Instant::now());
    assert_eq!(
        after_rev.hal_cmds,
        vec![HalCommand::PowerHold { hold: false }]
    );
    ctrl2.shutdown_all();
}

#[test]
fn p1_2_wake_after_sleep_teardown_recovers_paused_ap_on_running() {
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();

    // Subtest A: Completed PostDrivePowerHold upload leaves wlan0 paused for sleep;
    // ACC turning back ON before power cut must asynchronously restore wlan0 AP!
    let h = TestHarness::new("p1-2-wake-hold", vec!["wlan0".into()], false, false);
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
    let (_, cmds, _) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(3), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(cmds.contains(&HalCommand::PowerHold { hold: false }));
    assert!(
        !h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into())),
        "sleep teardown must leave AP paused during PowerHold"
    );

    let (_, wake_cmds, _) = poll_until(&mut ctrl, running, Duration::from_secs(2), |c, _| {
        !c.is_sta_draining()
            && h.wifi_ops
                .lock()
                .unwrap()
                .contains(&WifiOp::RestoreApMode("wlan0".into()))
    });
    assert!(wake_cmds.contains(&HalCommand::PowerHold { hold: true }));
    assert!(
        h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into())),
        "ACC-ON after ReleasedAwaitingShutdown must run gl-ap-restore on wlan0"
    );
    ctrl.shutdown_all();

    // Subtest B: Live SSH on wlan0 cancelled by ShutdownRequested tears down for sleep (ZERO
    // RestoreApMode during shutdown), then resumes Running -> recovers wlan0 AP!
    let mut ssh_cfg = cfg.clone();
    ssh_cfg.developer_mode_enabled = true;
    let h2 = TestHarness::new("p1-2-wake-shutdown", vec!["wlan0".into()], false, true);
    h2.save_config(&ssh_cfg);
    let mut ctrl2 = h2.build_controller();
    let _ = ctrl2.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        running,
        Instant::now(),
    );
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_secs(2) {
        if h2
            .wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::StopApServices("wlan0".into()))
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let _ = ctrl2.on_shutdown_requested(ShutdownReason::AccOff);
    // Wait briefly for the cancelled STA worker to finish teardown_for_sleep().
    let _ = poll_until(
        &mut ctrl2,
        DevSyncVehicleCtx {
            awake: false,
            power_phase: PowerPhase::Quiescing,
            ..running
        },
        Duration::from_secs(2),
        |c, _| !c.is_sta_draining(),
    );
    assert!(
        !h2.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into())),
        "StaLiveSsh cancelled by ShutdownRequested must tear down for sleep"
    );
    let _ = poll_until(&mut ctrl2, running, Duration::from_secs(2), |c, _| {
        !c.is_sta_draining()
            && h2
                .wifi_ops
                .lock()
                .unwrap()
                .contains(&WifiOp::RestoreApMode("wlan0".into()))
    });
    assert!(
        h2.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into())),
        "ACC-ON after cancelled ShutdownRequested must recover wlan0 AP"
    );
    ctrl2.shutdown_all();
}

#[test]
fn p1_3_qr_teardown_is_non_blocking_under_slow_http_client_and_bounded_on_shutdown() {
    let h = TestHarness::new("p1-3-qr-nonblock", vec!["wlan0".into()], false, false);
    let mut ctrl = h.build_controller();
    let vctx = parked_running();

    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let setup_url = ctrl.setup_url().expect("QR running");
    let hp = setup_url.strip_prefix("HTTP://").unwrap();
    let addr: SocketAddr = hp.parse().unwrap();

    // Hold an incomplete HTTP request open so the single-threaded setup server sits inside
    // `handle_connection` waiting on socket read (would stall synchronous `shutdown()` up to 3 s!).
    let mut slow_client = TcpStream::connect(addr).expect("connect slow client");
    slow_client
        .write_all(b"GET /api/state HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .unwrap();
    thread::sleep(Duration::from_millis(25));

    // Shifting into Reverse must NOT block the 60 Hz compositor loop!
    let mut rev = vctx;
    rev.interlock = VehicleInterlock::Reverse;
    let t0 = Instant::now();
    let out = ctrl.poll(rev, Instant::now());
    assert!(
        t0.elapsed() < Duration::from_millis(30),
        "Reverse QR teardown must be strictly non-blocking, took {:?}",
        t0.elapsed()
    );
    assert!(!ctrl.is_qr_running());
    assert!(out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevWifiSetupUpdate(u) if u.phase == DevQrPhase::Inactive
    )));

    // ShutdownRequested while slow client still holds draining QR stays bounded (< 150 ms).
    let t1 = Instant::now();
    let _ = ctrl.on_shutdown_requested(ShutdownReason::AccOff);
    assert!(
        t1.elapsed() < Duration::from_millis(160),
        "ShutdownRequested must remain bounded even with slow QR client, took {:?}",
        t1.elapsed()
    );

    // Dropping the slow client lets draining QR exit and be reaped cleanly on next poll.
    drop(slow_client);
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        let _ = c;
        true
    });
    ctrl.shutdown_all();
}

#[test]
fn p1_4_live_usb_ssh_adb_approval_never_writes_state_dir_or_clobbers_config() {
    let h = TestHarness::new("p1-4-live-usb-ssh", vec!["wlan0".into()], false, false);
    // Start with a completely EMPTY state_dir (zero dev-sync.json on disk!).
    assert!(fs::read_dir(&h.state_dir).unwrap().next().is_none());

    // Build controller in Live-USB Try mode and configure a Home network via Companion QR
    // (which runs with state_dir = None in Live-USB mode) + enable Developer Mode!
    let mut ctrl = h.build_controller();
    let live_ctx = DevSyncVehicleCtx {
        storage: StorageTarget::LiveUsbTry,
        ..parked_running()
    };
    let _ = ctrl.handle_action(
        DevSyncAction::SetDeveloperMode { enabled: true },
        live_ctx,
        Instant::now(),
    );
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, live_ctx, Instant::now());
    let setup_url = ctrl.setup_url().expect("QR running");
    let hp = setup_url.strip_prefix("HTTP://").unwrap();
    let addr: SocketAddr = hp.parse().unwrap();
    let net_body = serde_json::json!({
        "id": "slot-1",
        "ssid": "LiveUsbLab",
        "mode": "auto_on_park",
        "auth_type": "wpa_psk",
        "psk": "LiveUsbSecretPass123"
    })
    .to_string();
    let post_resp = http_raw(
        addr,
        &format!(
            "POST /api/networks HTTP/1.1\r\nHost: {hp}\r\nOrigin: http://{hp}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{net_body}",
            net_body.len()
        ),
    );
    assert!(post_resp.starts_with("HTTP/1.1 200"));
    let _ = poll_until(&mut ctrl, live_ctx, Duration::from_secs(2), |c, _| {
        c.config().effective_networks().len() == 1
    });
    let _ = ctrl.handle_action(DevSyncAction::StopDevWifiSetup, live_ctx, Instant::now());

    // Start Live SSH in Live-USB Try mode and wait until Active.
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        live_ctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, live_ctx, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    assert!(ctrl.is_live_ssh_running());
    let live_sshd_conf = fs::read_to_string(h.env.ssh_runtime_dir.join("sshd_config"))
        .expect("sshd_config written on Live-USB Try");
    assert!(live_sshd_conf.contains(&format!(
        "AuthorizedKeysFile {}\n",
        h.env.ssh_runtime_dir.join("authorized_keys").display()
    )));
    assert!(live_sshd_conf.contains(&format!("--sock {}", h.env.ssh_auth_sock_path.display())));
    assert!(!live_sshd_conf.contains("--no-state-dir"));

    // Approve BOTH a plain Ed25519 key AND an OpenSSH CA cert via ADB-style broker.
    assert_adb_plain_key_approval(&h, &mut ctrl, live_ctx);
    assert_adb_ca_cert_approval(&h, &mut ctrl, live_ctx);

    // 1. ZERO writes to persistent state_dir (must still be 100% empty!).
    assert!(
        fs::read_dir(&h.state_dir).unwrap().next().is_none(),
        "Live-USB Try SSH approval must NEVER write files into state_dir"
    );
    // 2. Live config preserved developer_mode_enabled + saved_networks while writing 2 entries to RAM authorized_keys!
    assert!(ctrl.config().developer_mode_enabled);
    assert_eq!(ctrl.config().effective_networks().len(), 1);
    assert_eq!(ctrl.config().effective_networks()[0].ssid, "LiveUsbLab");
    assert_eq!(
        count_authorized_keys_file(&h.env.ssh_runtime_dir.join("authorized_keys")),
        2
    );
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 2);
    assert!(ctrl.is_live_ssh_running());

    // Stop Live SSH and shutdown -> ephemeral runtime authorized_keys is scrubbed cleanly.
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: false },
        live_ctx,
        Instant::now(),
    );
    ctrl.shutdown_all();
    assert!(!h.env.ssh_runtime_dir.join("authorized_keys").exists());
    assert!(fs::read_dir(&h.state_dir).unwrap().next().is_none());
}

#[test]
fn p2_1_and_p2_2_shutdown_tears_down_live_ssh_for_sleep_and_resets_kodo_ui() {
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.upsert_network(slot_wpa("slot-1", "HomeLab", WifiConnectMode::AutoOnPark))
        .unwrap();

    // Subtest A: Live SSH active -> poll() with awake=false (Quiescing) tears down for sleep
    // (ZERO RestoreApMode), then later Running wake restores wlan0 AP cleanly!
    let h = TestHarness::new("p2-1-ssh-sleep", vec!["wlan0".into()], false, false);
    h.save_config(&cfg);
    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        vctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    let quiescing = DevSyncVehicleCtx {
        awake: false,
        power_phase: PowerPhase::Quiescing,
        ..vctx
    };
    let q_out = ctrl.poll(quiescing, Instant::now());
    assert!(q_out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Off
    )));
    let _ = poll_until(&mut ctrl, quiescing, Duration::from_secs(2), |c, _| {
        !c.is_sta_draining()
    });
    assert!(
        !h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into())),
        "sleep/Quiescing SSH teardown must NOT restart hostapd"
    );
    // Later wake to Running recovers wlan0 AP via gl-ap-restore!
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        !c.is_sta_draining()
            && h.wifi_ops
                .lock()
                .unwrap()
                .contains(&WifiOp::RestoreApMode("wlan0".into()))
    });
    assert!(
        h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into()))
    );
    ctrl.shutdown_all();

    // Subtest B: on_shutdown_requested() emits Kodo UI reset inputs (Upload Idle) for an active
    // wlan1 manual upload that unblock a real KodoEngine after a cancelled shutdown, with ZERO
    // wlan0 AP teardown or RestoreApMode!
    let h2 = TestHarness::new(
        "p2-2-shutdown-ui",
        vec!["wlan0".into(), "wlan1".into()],
        false,
        true,
    );
    h2.save_config(&cfg);
    let mut ctrl2 = h2.build_controller();
    let _ = ctrl2.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_secs(2) {
        if h2
            .wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::SwitchToManaged("wlan1".into()))
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    let mut eng = KodoEngine::new_live();
    eng.handle_input(KodoInput::WakeSleep { awake: true }, 1.0);
    eng.handle_input(
        KodoInput::DevSyncConfigSnapshot(ctrl2.config_snapshot()),
        1.05,
    );
    // Navigate KodoEngine straight to Settings -> System -> Developer Options -> Upload Diagnostics.
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 1.10);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        1.15,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), 1.20);
    let dev_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::SystemDeveloperOptions)
        .expect("SystemDeveloperOptions row visible when developer_mode=true");
    for step in 0..dev_idx {
        eng.handle_input(KodoInput::CommanderRotate(1), 1.22 + (step as f64) * 0.01);
    }
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.35);
    let upload_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::DevUploadLogsNow)
        .expect("DevUploadLogsNow row inside Developer Options");
    for step in 0..upload_idx {
        eng.handle_input(KodoInput::CommanderRotate(1), 1.40 + (step as f64) * 0.01);
    }
    let _ = eng.drain_actions().count();

    // While Uploading, pressing Upload Diagnostics Now is blocked (emits 0 actions).
    eng.handle_input(
        KodoInput::DevUploadStatusUpdate(greenlight_kodo::state::DevUploadStatusUi {
            state: DevUploadState::Uploading,
            queued_drives: 0,
            last_upload_age: greenlight_kodo::state::StackStr::new(),
            detail: greenlight_kodo::state::StackStr::new(),
        }),
        1.50,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.55);
    assert!(
        eng.drain_actions().next().is_none(),
        "TriggerDevUploadNow must be suppressed while Uploading"
    );

    // on_shutdown_requested() returns DevUploadStatusUpdate(Idle) which unblocks KodoEngine!
    let shut_out = ctrl2.on_shutdown_requested(ShutdownReason::AccOff);
    assert!(shut_out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u) if u.state == DevUploadState::Idle
    )));
    for ki in shut_out.kodo_inputs {
        eng.handle_input(ki, 2.0);
    }
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.10);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::TriggerDevUploadNow),
        "KodoEngine must accept TriggerDevUploadNow after on_shutdown_requested resets state to Idle"
    );

    ctrl2.shutdown_all();
    assert!(
        !h2.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into()))
    );
}

#[test]
fn power_hold_with_active_live_ssh_drains_non_blocking_without_hostapd_restart() {
    // Live SSH teardown takes 220 ms (exceeding the old 150 ms blocking wait); entering
    // PowerPhase::PowerHold must NOT block the 60 Hz loop, must NOT restart hostapd, and must
    // launch the post-drive upload cleanly once teardown completes.
    let h = TestHarness::with_wifi_behavior(
        "p1-4-hold-wait-drain",
        vec!["wlan0".into()],
        MockWifiBehavior {
            stop_sta_delay_ms: 220,
            ..MockWifiBehavior::default()
        },
        false,
    );
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let running = parked_running();
    let _ = ctrl.poll(running, Instant::now());
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        running,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, running, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    assert!(ctrl.is_live_ssh_running());

    // Transition straight into PowerHold (even if awake hasn't flipped false on the first frame!).
    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let t0 = Instant::now();
    let first_hold = ctrl.poll(hold_ctx, Instant::now());
    assert!(
        t0.elapsed() < Duration::from_millis(40),
        "PowerHold entry must transition to WaitingDrain non-blockingly, took {:?}",
        t0.elapsed()
    );
    assert!(
        !first_hold
            .hal_cmds
            .contains(&HalCommand::PowerHold { hold: false }),
        "PowerHold must wait for Live SSH teardown instead of giving up early"
    );

    // Poll until Live SSH finishes its 220 ms teardown, post-drive upload runs, and hold releases!
    let (_, cmds, disc) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(4), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(disc);
    assert!(cmds.contains(&HalCommand::PowerHold { hold: false }));
    assert_eq!(h.uploads.lock().unwrap().len(), 1);
    assert!(
        !h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::RestoreApMode("wlan0".into())),
        "PowerHold entry must tear down Live SSH for sleep without restarting hostapd"
    );
    ctrl.shutdown_all();
}

#[test]
fn drain_diag_queue_reclamps_per_bundle_timeout_to_remaining_deadline() {
    struct TimingUploader {
        timeouts: Arc<Mutex<Vec<Duration>>>,
        timeout: Duration,
        sleep_per_upload: Duration,
    }
    impl LogUploader for TimingUploader {
        fn upload_bundle(
            &mut self,
            base_url: &str,
            filename: &str,
            gz_bytes: &[u8],
            _bearer_token: Option<&str>,
        ) -> Result<UploadReceipt, LogBundleError> {
            self.timeouts.lock().unwrap().push(self.timeout);
            thread::sleep(self.sleep_per_upload);
            Ok(UploadReceipt {
                status: 200,
                bytes_sent: gz_bytes.len(),
                target_url: format!("{base_url}/{filename}"),
            })
        }
    }

    let mut h = TestHarness::new("p2-1-reclamp", vec!["wlan0".into()], false, false);
    h.env.post_drive_budget = Duration::from_secs(5);
    let recorded_timeouts: Arc<Mutex<Vec<Duration>>> = Arc::new(Mutex::new(Vec::new()));
    let rt_c = Arc::clone(&recorded_timeouts);
    h.env.uploader_factory = Arc::new(move |_cfg, _env, total_timeout, _cancel| {
        Box::new(TimingUploader {
            timeouts: Arc::clone(&rt_c),
            timeout: total_timeout,
            sleep_per_upload: Duration::from_millis(1_800),
        })
    });

    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let queue = h.env.diag_queue();
    let gate = DiagQueueGate {
        p4_rw_ready: true,
        live_usb: false,
    };
    for idx in 1..=3 {
        queue
            .enqueue(
                gate,
                &format!("queued-drive-{idx:03}.tar.gz"),
                b"\x1f\x8b\x08\x00mock-gz",
            )
            .unwrap();
    }

    let mut ctrl = h.build_controller();
    let _ = ctrl.poll(parked_running(), Instant::now());
    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let (_, cmds, _) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(8), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(cmds.contains(&HalCommand::PowerHold { hold: false }));

    let seen = recorded_timeouts.lock().unwrap().clone();
    assert_eq!(
        seen.len(),
        2,
        "expected live + 1 queued bundle before rem < 2 s bail, got {seen:?}"
    );
    assert!(
        seen[1] < seen[0] - Duration::from_millis(1_200),
        "queued bundle timeout must shrink strictly with remaining deadline: {seen:?}"
    );
    assert_eq!(queue.list_queued().unwrap().len(), 2);
    ctrl.shutdown_all();
}

#[test]
fn sta_wifi_scanner_filters_away_and_aborts_on_cancel() {
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    cfg.upsert_network(slot_wpa(
        "slot-2",
        "HomeBackup",
        WifiConnectMode::AutoOnPark,
    ))
    .unwrap();

    // Case A: Cancelable STA scanner sees only unrelated SSIDs -> fast away-from-home enqueue
    // with ZERO STA connect attempts.
    let mut h = TestHarness::new("p2-2-scan-miss", vec!["wlan0".into()], false, false);
    h.env.sta_wifi_scanner = Some(Arc::new(|_iface, _cancel| {
        vec!["CoffeeShop".to_string(), "Neighbor5G".to_string()]
    }));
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
    assert!(h.wifi_ops.lock().unwrap().is_empty());
    assert_eq!(h.env.diag_queue().list_queued().unwrap().len(), 1);
    ctrl.shutdown_all();

    // Case B: Cancel asserted mid-scan on wlan1 aborts promptly with ZERO STA connect attempts!
    let mut h2 = TestHarness::new(
        "p2-2-scan-cancel",
        vec!["wlan0".into(), "wlan1".into()],
        false,
        false,
    );
    let scan_started = Arc::new(AtomicBool::new(false));
    let scan_started_c = Arc::clone(&scan_started);
    h2.env.sta_wifi_scanner = Some(Arc::new(move |_iface, cancel| {
        scan_started_c.store(true, Ordering::Release);
        let dl = Instant::now() + Duration::from_secs(3);
        while Instant::now() < dl {
            if cancel.load(Ordering::Acquire) {
                return Vec::new();
            }
            thread::sleep(Duration::from_millis(5));
        }
        vec!["HomeNet".to_string()]
    }));
    h2.save_config(&cfg);
    let mut ctrl2 = h2.build_controller();
    let vctx = parked_running();
    let _ = ctrl2.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    let ws = Instant::now();
    while ws.elapsed() < Duration::from_secs(2) && !scan_started.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(scan_started.load(Ordering::Acquire));

    let mut unparked = vctx;
    unparked.interlock = VehicleInterlock::Unparked;
    let t0 = Instant::now();
    let _ = ctrl2.poll(unparked, Instant::now());
    ctrl2.shutdown_all();
    assert!(t0.elapsed() < Duration::from_millis(250));
    assert!(
        h2.wifi_ops.lock().unwrap().is_empty(),
        "cancel during SSID scan must abort before pausing AP or attempting STA connect"
    );
}

#[test]
fn radio_fsm_exclusive_wlan0_transitions_and_draining_invariants() {
    let h = TestHarness::new("fsm-wlan0-excl", vec!["wlan0".into()], false, true);
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.upsert_network(slot_wpa("slot-1", "HomeLab", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApIdle);
    assert!(!ctrl.is_sta_sync_or_power_hold_active());
    assert_eq!(ctrl.aux_wlan1_state(), AuxWlan1Tag::Idle);

    // ApIdle -> ApCompanion
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert!(!ctrl.is_sta_sync_or_power_hold_active());

    // Single-radio manual upload NEVER preempts ApCompanion or tears down wlan0 CarPlay AP!
    let up_skip = ctrl.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    assert!(up_skip.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u) if u.state == DevUploadState::Failed
    )));
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert!(ctrl.is_qr_running());

    // Stop Companion cleanly -> ApIdle, then ApIdle -> StaLiveSsh.
    let _ = ctrl.handle_action(DevSyncAction::StopDevWifiSetup, vctx, Instant::now());
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.wlan0_state() == Wlan0RadioTag::ApIdle && !c.is_qr_running()
    });
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        vctx,
        Instant::now(),
    );
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::StaLiveSsh);
    assert!(ctrl.is_sta_sync_or_power_hold_active());
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    // While StaLiveSsh owns wlan0, Companion QR and manual upload are both rejected cleanly.
    let qr_rej = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    assert!(qr_rej.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevWifiSetupUpdate(u)
            if u.phase == DevQrPhase::Failed && u.error.as_str().contains("Live SSH")
    )));
    let up_rej = ctrl.handle_action(DevSyncAction::TriggerDevUploadNow, vctx, Instant::now());
    assert!(up_rej.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u) if u.state == DevUploadState::Failed
    )));

    // Sleep/Quiescing teardown moves StaLiveSsh -> Draining -> PausedForSleep (NO bool flag!).
    let quiescing = DevSyncVehicleCtx {
        awake: false,
        power_phase: PowerPhase::Quiescing,
        ..vctx
    };
    let _ = ctrl.poll(quiescing, Instant::now());
    let _ = poll_until(&mut ctrl, quiescing, Duration::from_secs(2), |c, _| {
        c.wlan0_state() == Wlan0RadioTag::PausedForSleep
    });
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::PausedForSleep);
    assert!(ctrl.is_sta_sync_or_power_hold_active());

    // Wake to PowerPhase::Running moves PausedForSleep -> RestoringAp -> ApIdle.
    let _ = ctrl.poll(vctx, Instant::now());
    assert!(matches!(
        ctrl.wlan0_state(),
        Wlan0RadioTag::RestoringAp | Wlan0RadioTag::ApIdle
    ));
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.wlan0_state() == Wlan0RadioTag::ApIdle
    });
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApIdle);
    assert!(!ctrl.is_sta_sync_or_power_hold_active());
    ctrl.shutdown_all();
}

#[test]
fn radio_fsm_interrupted_ap_restore_and_paused_reentry_preserve_paused_for_sleep() {
    let mut h = TestHarness::with_wifi_behavior(
        "fsm-paused-reentry",
        vec!["wlan0".into()],
        MockWifiBehavior {
            restore_ap_delay_ms: 160,
            ..MockWifiBehavior::default()
        },
        false,
    );
    let force_away = Arc::new(AtomicBool::new(false));
    let force_away_c = Arc::clone(&force_away);
    h.env.sta_wifi_scanner = Some(Arc::new(move |_iface, _cancel| {
        if force_away_c.load(Ordering::Acquire) {
            vec!["CoffeeShop".to_string()]
        } else {
            vec!["HomeNet".to_string()]
        }
    }));
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let running = parked_running();
    let _ = ctrl.poll(running, Instant::now());

    // 1. Complete PowerHold #1 at home -> wlan0 lands in PausedForSleep.
    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let _ = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(3), |c, _| {
        c.wlan0_state() == Wlan0RadioTag::PausedForSleep
    });
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::PausedForSleep);

    // 2. Wake to Running -> enters RestoringAp (160 ms slow restore), then interrupt with
    // ShutdownRequested before it completes -> Draining (was_interrupted_restore=true) -> MUST
    // land back in PausedForSleep (NEVER ApIdle)!
    let _ = ctrl.poll(running, Instant::now());
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::RestoringAp);
    thread::sleep(Duration::from_millis(20));
    let _ = ctrl.on_shutdown_requested(ShutdownReason::AccOff);
    let quiescing = DevSyncVehicleCtx {
        awake: false,
        power_phase: PowerPhase::Quiescing,
        ..running
    };
    let _ = poll_until(&mut ctrl, quiescing, Duration::from_secs(2), |c, _| {
        !c.is_sta_draining()
    });
    assert_eq!(
        ctrl.wlan0_state(),
        Wlan0RadioTag::PausedForSleep,
        "interrupted RestoringAp must land back in PausedForSleep"
    );

    // 3. Re-enter PowerHold #2 directly from PausedForSleep, but now away-from-home scan miss
    // exits without touching STA -> MUST preserve initial_ap_paused and stay PausedForSleep!
    force_away.store(true, Ordering::Release);
    let (_, cmds2, _) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(3), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(cmds2.contains(&HalCommand::PowerHold { hold: false }));
    assert_eq!(
        ctrl.wlan0_state(),
        Wlan0RadioTag::PausedForSleep,
        "fast scan-miss PowerHold launched from PausedForSleep must remain PausedForSleep"
    );

    // 4. Final Running wake restores wlan0 AP cleanly to ApIdle!
    let _ = ctrl.poll(running, Instant::now());
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::RestoringAp);
    let _ = poll_until(&mut ctrl, running, Duration::from_secs(2), |c, _| {
        c.wlan0_state() == Wlan0RadioTag::ApIdle
    });
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApIdle);
    ctrl.shutdown_all();
}

#[test]
fn radio_fsm_dual_radio_wlan1_never_mutates_wlan0_ap_companion_or_sleep_state() {
    let h = TestHarness::with_wifi_behavior(
        "fsm-dual-radio",
        vec!["wlan0".into(), "wlan1".into()],
        MockWifiBehavior {
            stop_sta_delay_ms: 140,
            ..MockWifiBehavior::default()
        },
        false,
    );
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.upsert_network(slot_wpa("slot-1", "HomeLab", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let _ = ctrl.poll(vctx, Instant::now());

    // Start Companion QR on wlan0, then Live SSH on aux_wlan1: both coexist cleanly!
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert_eq!(ctrl.aux_wlan1_state(), AuxWlan1Tag::Idle);

    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        vctx,
        Instant::now(),
    );
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert_eq!(ctrl.aux_wlan1_state(), AuxWlan1Tag::LiveSsh);
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);

    // Stopping aux_wlan1 Live SSH drains aux_wlan1 -> Idle while wlan0 stays ApCompanion!
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: false },
        vctx,
        Instant::now(),
    );
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.aux_wlan1_state() == AuxWlan1Tag::Idle
    });
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert_eq!(ctrl.aux_wlan1_state(), AuxWlan1Tag::Idle);
    assert!(
        !h.wifi_ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, WifiOp::StopApServices(_) | WifiOp::RestoreApMode(_)))
    );

    // Re-start Live SSH on aux_wlan1, then enter PowerHold -> preempts ApCompanion & drains
    // aux_wlan1 via WaitingDrain before launching StaPowerHoldUpload strictly on wlan0!
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        vctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let _ = ctrl.poll(hold_ctx, Instant::now());
    assert!(matches!(
        ctrl.hold_state(),
        crate::supervisor::dev_sync::PostDriveHoldState::WaitingDrain { .. }
    ));
    assert_eq!(ctrl.aux_wlan1_state(), AuxWlan1Tag::Draining);

    let (_, cmds, _) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(4), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(cmds.contains(&HalCommand::PowerHold { hold: false }));
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::PausedForSleep);
    assert_eq!(ctrl.aux_wlan1_state(), AuxWlan1Tag::Idle);
    assert!(
        h.wifi_ops
            .lock()
            .unwrap()
            .contains(&WifiOp::StopApServices("wlan0".into()))
    );
    ctrl.shutdown_all();
}

#[test]
fn standing_ssh_auto_starts_from_authorized_keys_survives_driving_and_forget_wifi() {
    let mut h = TestHarness::new("stand-ssh", vec!["wlan0".into()], false, false);
    h.env.net_ipv4_detector = Arc::new(|| {
        vec![
            ("wlan0".to_string(), Ipv4Addr::new(192, 168, 100, 1)),
            ("eth0".to_string(), Ipv4Addr::new(10, 20, 30, 40)),
        ]
    });

    let trusted_key = Ed25519SigningKey::from_seed([0x51; 32]);
    let mut trusted_blob = Vec::new();
    ssh_wire_string(&mut trusted_blob, b"ssh-ed25519");
    ssh_wire_string(&mut trusted_blob, &trusted_key.public_key().0);
    let trusted_b64 = base64_encode(&trusted_blob);

    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.upsert_network(slot_wpa("slot-1", "GarageNet", WifiConnectMode::AutoOnPark))
        .unwrap();
    h.save_config(&cfg);
    let auth_file = authorized_keys_path(&h.state_dir);
    let initial_auth = format!("# owner laptop\nssh-ed25519 {trusted_b64} dev@laptop\n");
    fs::write(&auth_file, &initial_auth).unwrap();
    fs::set_permissions(&auth_file, fs::Permissions::from_mode(0o600)).unwrap();

    let mut ctrl = h.build_controller();
    let vctx = parked_running();

    // Auto-starts standing sshd on 0.0.0.0:2222 using native `<state_dir>/authorized_keys` & ZERO AP pause.
    let (evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert!(ctrl.is_standing_ssh_ready());
    assert!(!ctrl.is_live_ssh_running());
    assert!(h.wifi_ops.lock().unwrap().is_empty());
    assert!(evts.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u)
            if u.state == DevLiveSshState::Off
                && u.reachable_ips.as_str() == "10.20.30.40 · 192.168.100.1"
                && u.trusted_ssh_count == Some(1)
    )));

    let conf = fs::read_to_string(h.env.ssh_runtime_dir.join("sshd_config"))
        .expect("standing sshd_config");
    assert!(conf.contains("ListenAddress 0.0.0.0"));
    assert!(conf.contains("Port 2222"));
    assert!(conf.contains(&format!("AuthorizedKeysFile {}\n", auth_file.display())));
    assert!(!conf.contains("TrustedUserCAKeys"));
    assert!(conf.contains("PasswordAuthentication no"));
    assert!(conf.contains("PermitRootLogin prohibit-password"));
    assert_eq!(fs::read_to_string(&auth_file).unwrap(), initial_auth);

    // Standing sshd stays running while driving (Unparked & Reverse) for native AuthorizedKeysFile!
    let mut driving = vctx;
    driving.interlock = VehicleInterlock::Unparked;
    let _ = ctrl.poll(driving, Instant::now());
    assert!(ctrl.is_standing_ssh_running());

    // Open interactive window while parked, start unknown key auth, then shift into Reverse:
    // modal & window close fail-closed, helper denied, YET standing sshd stays up!
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        vctx,
        Instant::now(),
    );
    thread::sleep(Duration::from_millis(30));

    let unknown_key = Ed25519SigningKey::from_seed([0x62; 32]);
    let mut unk_blob = Vec::new();
    ssh_wire_string(&mut unk_blob, b"ssh-ed25519");
    ssh_wire_string(&mut unk_blob, &unknown_key.public_key().0);
    let unk_b64 = base64_encode(&unk_blob);
    let unk_fp = format_ssh_sha256_fingerprint(&unk_blob);
    let sock_c = h.env.ssh_auth_sock_path.clone();
    let unk_helper = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &unk_b64,
            &unk_fp,
            &sock_c,
            Duration::from_secs(3),
        )
    });
    let (prompt_evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs
            .iter()
            .any(|k| matches!(k, KodoInput::DevSshAuthPrompt { .. }))
    });
    assert!(
        prompt_evts
            .iter()
            .any(|k| matches!(k, KodoInput::DevSshAuthPrompt { .. }))
    );

    let mut rev = vctx;
    rev.interlock = VehicleInterlock::Reverse;
    let rev_out = ctrl.poll(rev, Instant::now());
    assert!(
        rev_out
            .kodo_inputs
            .iter()
            .any(|k| matches!(k, KodoInput::DevSshAuthPromptDismissed { .. }))
    );
    assert!(rev_out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u) if u.auth_window_remaining_s == 0
    )));
    assert!(unk_helper.join().unwrap().is_none());
    assert!(ctrl.is_standing_ssh_running());

    // Turning Developer Mode OFF stops standing sshd and cleans up runtime socket while preserving authorized_keys.
    let _ = ctrl.handle_action(
        DevSyncAction::SetDeveloperMode { enabled: false },
        vctx,
        Instant::now(),
    );
    assert!(!ctrl.is_standing_ssh_running());
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |_, _| {
        !h.env.ssh_auth_sock_path.exists()
    });
    assert!(!h.env.ssh_auth_sock_path.exists());
    assert_eq!(fs::read_to_string(&auth_file).unwrap(), initial_auth);

    // Re-enabling Developer Mode auto-starts standing sshd again; Forget Saved Wi-Fi is strictly
    // Wi-Fi-only (clears networks, preserves `<state_dir>/authorized_keys`, keeps standing sshd UP!).
    let _ = ctrl.handle_action(
        DevSyncAction::SetDeveloperMode { enabled: true },
        vctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert!(ctrl.is_standing_ssh_ready());

    let forgot_out = ctrl.handle_action(DevSyncAction::ForgetDevHomeWifi, vctx, Instant::now());
    assert!(ctrl.config().effective_networks().is_empty());
    assert!(ctrl.is_standing_ssh_running());
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 1);
    assert_eq!(fs::read_to_string(&auth_file).unwrap(), initial_auth);
    assert!(forgot_out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevSyncConfigSnapshot(s) if s.saved_network_count == 0 && s.trusted_ssh_count == 1
    )));
    ctrl.shutdown_all();
    assert!(!h.env.ssh_auth_sock_path.exists());
    assert_eq!(fs::read_to_string(&auth_file).unwrap(), initial_auth);
}

#[test]
fn direct_authorize_window_without_home_wifi_supports_allow_once_and_always_allow() {
    let h = TestHarness::new("dir-auth", vec!["wlan0".into()], false, false);
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();

    // 0 trusted keys -> standing sshd stays OFF (0 open ports) while previewing reachable AP IP.
    let p0 = ctrl.poll(vctx, Instant::now());
    assert!(!ctrl.is_standing_ssh_running());
    assert!(p0.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u)
            if u.state == DevLiveSshState::Off
                && u.reachable_ips.as_str() == "192.168.100.1"
                && u.trusted_ssh_count == Some(0)
    )));

    // Part A: Direct Authorize Window with AllowOnce stays alive through phase-2 signed auth,
    // writes ZERO disk files, then stops cleanly on unpark (0 trusted keys).
    let open_out = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        vctx,
        Instant::now(),
    );
    assert!(open_out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u) if u.auth_window_remaining_s == 60
    )));
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert!(ctrl.is_standing_ssh_ready());
    assert!(!ctrl.is_live_ssh_running());

    let once_key = Ed25519SigningKey::from_seed([0x71; 32]);
    let mut once_blob = Vec::new();
    ssh_wire_string(&mut once_blob, b"ssh-ed25519");
    ssh_wire_string(&mut once_blob, &once_key.public_key().0);
    let once_b64 = base64_encode(&once_blob);
    let once_fp = format_ssh_sha256_fingerprint(&once_blob);

    let sock_c = h.env.ssh_auth_sock_path.clone();
    let b64_c = once_b64.clone();
    let fp_c = once_fp.clone();
    let phase1 = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &b64_c,
            &fp_c,
            &sock_c,
            Duration::from_secs(3),
        )
    });
    let (evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs
            .iter()
            .any(|k| matches!(k, KodoInput::DevSshAuthPrompt { .. }))
    });
    let req_id = evts
        .iter()
        .find_map(|k| match k {
            KodoInput::DevSshAuthPrompt { request_id, .. } => Some(*request_id),
            _ => None,
        })
        .expect("AllowOnce prompt");
    let _ = ctrl.handle_action(
        DevSyncAction::RespondDevSshAuth {
            request_id: req_id,
            decision: KodoSshAuthDecision::AllowOnce,
        },
        vctx,
        Instant::now(),
    );
    assert_eq!(
        phase1.join().unwrap().expect("phase-1 AllowOnce"),
        format!("ssh-ed25519 {once_b64}")
    );
    assert!(!authorized_keys_path(&h.state_dir).exists());
    // Standing sshd + broker must stay alive for OpenSSH phase-2 signed auth!
    let _ = ctrl.poll(vctx, Instant::now());
    assert!(ctrl.is_standing_ssh_running());
    let phase2 = evaluate_ssh_auth(
        "root",
        "ssh-ed25519",
        &once_b64,
        &once_fp,
        &h.env.ssh_auth_sock_path,
        Duration::from_secs(2),
    )
    .expect("phase-2 AllowOnce grace");
    assert_eq!(phase2, format!("ssh-ed25519 {once_b64}"));

    // Unparking clears allow-once grace and stops standing sshd cleanly since 0 keys are trusted.
    let mut unparked = vctx;
    unparked.interlock = VehicleInterlock::Unparked;
    let _ = ctrl.poll(unparked, Instant::now());
    assert!(!ctrl.is_standing_ssh_running());
    let _ = poll_until(&mut ctrl, unparked, Duration::from_secs(2), |_, _| {
        !h.env.ssh_auth_sock_path.exists()
    });

    // Part B: Direct Authorize Window with AlwaysAllow persists key to native authorized_keys
    // & keeps standing sshd running!
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        vctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert_adb_plain_key_approval(&h, &mut ctrl, vctx);
    let _ = ctrl.poll(unparked, Instant::now());
    assert!(ctrl.is_standing_ssh_running());
    assert!(h.wifi_ops.lock().unwrap().is_empty());
    ctrl.shutdown_all();
}

fn approve_ephemeral_key(
    h: &TestHarness,
    ctrl: &mut DevSyncController,
    live_ctx: DevSyncVehicleCtx,
    key_b64: &str,
    key_fp: &str,
    expected_count: u16,
) {
    let sock_c = h.env.ssh_auth_sock_path.clone();
    let b64_c = key_b64.to_string();
    let fp_c = key_fp.to_string();
    let helper = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &b64_c,
            &fp_c,
            &sock_c,
            Duration::from_secs(3),
        )
    });
    let (evts, _, _) = poll_until(ctrl, live_ctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs
            .iter()
            .any(|k| matches!(k, KodoInput::DevSshAuthPrompt { .. }))
    });
    let req_id = evts
        .iter()
        .find_map(|k| match k {
            KodoInput::DevSshAuthPrompt { request_id, .. } => Some(*request_id),
            _ => None,
        })
        .expect("Live-USB Try must prompt for ephemeral key");
    let _ = ctrl.handle_action(
        DevSyncAction::RespondDevSshAuth {
            request_id: req_id,
            decision: KodoSshAuthDecision::AlwaysAllow,
        },
        live_ctx,
        Instant::now(),
    );
    assert_eq!(
        helper.join().unwrap().expect("ephemeral AlwaysAllow"),
        format!("ssh-ed25519 {key_b64}")
    );
    let _ = poll_until(ctrl, live_ctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.trusted_ssh_count == Some(expected_count)
            )
        })
    });
}

#[test]
fn live_usb_try_never_auto_starts_from_disk_keys_and_uses_ephemeral_mode() {
    let h = TestHarness::new("live-iso", vec!["wlan0".into()], false, false);
    let disk_key = Ed25519SigningKey::from_seed([0x88; 32]);
    let mut disk_blob = Vec::new();
    ssh_wire_string(&mut disk_blob, b"ssh-ed25519");
    ssh_wire_string(&mut disk_blob, &disk_key.public_key().0);
    let disk_b64 = base64_encode(&disk_blob);
    let disk_fp = format_ssh_sha256_fingerprint(&disk_blob);

    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    h.save_config(&cfg);
    let disk_auth = authorized_keys_path(&h.state_dir);
    let disk_auth_before = format!("ssh-ed25519 {disk_b64} persisted-disk-key\n");
    fs::write(&disk_auth, &disk_auth_before).unwrap();
    let disk_before = fs::read_to_string(h.state_dir.join("dev-sync.json")).unwrap();

    let mut ctrl = h.build_controller();
    let live_ctx = DevSyncVehicleCtx {
        storage: StorageTarget::LiveUsbTry,
        ..parked_running()
    };

    // Even though state_dir holds a persisted authorized_keys, Live-USB Try MUST NOT auto-start sshd
    // and config_snapshot() must report 0 trusted keys (not the ignored disk key)!
    let _ = ctrl.poll(live_ctx, Instant::now());
    assert!(!ctrl.is_standing_ssh_running());
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 0);
    assert!(!ctrl.config_snapshot().ssh_configured);

    // Explicitly opening Authorize Window starts ephemeral standing sshd using `<runtime_dir>/authorized_keys`.
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        live_ctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, live_ctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    let runtime_auth = h.env.ssh_runtime_dir.join("authorized_keys");
    let conf = fs::read_to_string(h.env.ssh_runtime_dir.join("sshd_config")).unwrap();
    assert!(conf.contains(&format!("AuthorizedKeysFile {}\n", runtime_auth.display())));
    assert!(conf.contains("ListenAddress 0.0.0.0"));
    assert!(h.env.ssh_runtime_dir.join("ssh_host_ed25519_key").is_file());
    assert!(!h.state_dir.join("ssh_host_ed25519_key").exists());

    // Approve key #1 (written to runtime_auth) then key #2 -> count == 2!
    approve_ephemeral_key(&h, &mut ctrl, live_ctx, &disk_b64, &disk_fp, 1);

    let key2 = Ed25519SigningKey::from_seed([0x89; 32]);
    let mut key2_blob = Vec::new();
    ssh_wire_string(&mut key2_blob, b"ssh-ed25519");
    ssh_wire_string(&mut key2_blob, &key2.public_key().0);
    let key2_b64 = base64_encode(&key2_blob);
    let key2_fp = format_ssh_sha256_fingerprint(&key2_blob);
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        live_ctx,
        Instant::now(),
    );
    thread::sleep(Duration::from_millis(30));
    approve_ephemeral_key(&h, &mut ctrl, live_ctx, &key2_b64, &key2_fp, 2);
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 2);
    assert_eq!(count_authorized_keys_file(&runtime_auth), 2);

    // Standing sshd stays running in RAM for the rest of the Live-USB session, even unparked!
    let mut live_unparked = live_ctx;
    live_unparked.interlock = VehicleInterlock::Unparked;
    let _ = ctrl.poll(live_unparked, Instant::now());
    assert!(ctrl.is_standing_ssh_running());

    // Dev Mode Off -> On AND cancelled ShutdownRequested -> Running wake MUST re-seed
    // `<runtime_dir>/authorized_keys` with BOTH keys from RAM with zero disk writes!
    let _ = ctrl.handle_action(
        DevSyncAction::SetDeveloperMode { enabled: false },
        live_ctx,
        Instant::now(),
    );
    assert!(!ctrl.is_standing_ssh_running());
    let _ = poll_until(&mut ctrl, live_ctx, Duration::from_secs(2), |_, _| {
        !h.env.ssh_auth_sock_path.exists() && !runtime_auth.exists()
    });
    assert!(!runtime_auth.exists());
    let _ = ctrl.handle_action(
        DevSyncAction::SetDeveloperMode { enabled: true },
        live_ctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, live_ctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    let reseeded_text = fs::read_to_string(&runtime_auth).unwrap();
    assert!(reseeded_text.contains(&format!("ssh-ed25519 {disk_b64}\n")));
    assert!(reseeded_text.contains(&format!("ssh-ed25519 {key2_b64}\n")));
    assert_eq!(count_authorized_keys_file(&runtime_auth), 2);

    // Cancelled shutdown -> Running wake also re-seeds cleanly with zero disk writes.
    let _ = ctrl.on_shutdown_requested(ShutdownReason::AccOff);
    let _ = poll_until(&mut ctrl, live_ctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    let woken_text = fs::read_to_string(&runtime_auth).unwrap();
    assert!(woken_text.contains(&format!("ssh-ed25519 {disk_b64}\n")));
    assert!(woken_text.contains(&format!("ssh-ed25519 {key2_b64}\n")));
    assert_eq!(
        fs::read_to_string(h.state_dir.join("dev-sync.json")).unwrap(),
        disk_before
    );
    assert_eq!(fs::read_to_string(&disk_auth).unwrap(), disk_auth_before);
    ctrl.shutdown_all();
    assert!(!runtime_auth.exists());
}

#[test]
fn standing_ssh_stops_on_shutdown_and_recovers_on_running_wake() {
    let h = TestHarness::new("stand-shut", vec!["wlan0".into()], false, false);
    let key = Ed25519SigningKey::from_seed([0x99; 32]);
    let mut blob = Vec::new();
    ssh_wire_string(&mut blob, b"ssh-ed25519");
    ssh_wire_string(&mut blob, &key.public_key().0);
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    h.save_config(&cfg);
    let auth_file = authorized_keys_path(&h.state_dir);
    fs::write(
        &auth_file,
        format!("ssh-ed25519 {} dev@car\n", base64_encode(&blob)),
    )
    .unwrap();

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert!(ctrl.is_standing_ssh_ready());

    let t0 = Instant::now();
    let _ = ctrl.on_shutdown_requested(ShutdownReason::AccOff);
    assert!(t0.elapsed() < Duration::from_millis(250));
    assert!(!ctrl.is_standing_ssh_running());
    let _ = poll_until(
        &mut ctrl,
        DevSyncVehicleCtx {
            awake: false,
            power_phase: PowerPhase::Quiescing,
            ..vctx
        },
        Duration::from_secs(2),
        |_, _| !h.env.ssh_auth_sock_path.exists(),
    );
    assert!(!h.env.ssh_auth_sock_path.exists());
    assert!(auth_file.is_file());

    // Cancelled shutdown / ACC-ON wake clears shutdown_inhibited and restores standing sshd.
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert!(ctrl.is_standing_ssh_ready());
    ctrl.shutdown_all();
}

#[test]
fn format_reachable_ssh_ips_prioritizes_home_sta_eth0_wlan1_then_ap() {
    let ifaces = vec![
        ("lo".to_string(), Ipv4Addr::LOCALHOST),
        ("wlan0".to_string(), Ipv4Addr::new(192, 168, 100, 1)),
        ("eth0".to_string(), Ipv4Addr::new(10, 20, 30, 40)),
        ("wlan1".to_string(), Ipv4Addr::new(192, 168, 50, 42)),
        ("usb0".to_string(), Ipv4Addr::new(169, 254, 1, 2)),
    ];
    assert!(has_eth0_ipv4(&ifaces));
    assert_eq!(
        format_reachable_ssh_ips(&ifaces, "wlan0", None),
        "10.20.30.40 · 192.168.50.42"
    );
    assert_eq!(
        format_reachable_ssh_ips(&ifaces, "wlan0", Some("192.168.50.42")),
        "192.168.50.42 · 10.20.30.40"
    );
    let ap_and_eth = vec![
        ("wlan0".to_string(), Ipv4Addr::new(192, 168, 100, 1)),
        ("eth0".to_string(), Ipv4Addr::new(10, 20, 30, 40)),
    ];
    assert_eq!(
        format_reachable_ssh_ips(&ap_and_eth, "wlan0", None),
        "10.20.30.40 · 192.168.100.1"
    );
    let ap_only = vec![("wlan0".to_string(), Ipv4Addr::new(192, 168, 100, 1))];
    assert!(!has_eth0_ipv4(&ap_only));
    assert_eq!(
        format_reachable_ssh_ips(&ap_only, "wlan0", None),
        "192.168.100.1"
    );
}

#[test]
fn companion_qr_save_concurrent_with_standing_ssh_approval_preserves_ssh_keys() {
    let h = TestHarness::new("qr-ssh-co", vec!["wlan0".into()], false, false);
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();

    // 1. Open Companion QR portal (snapshots config when 0 SSH keys exist).
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let setup_url = ctrl.setup_url().expect("QR running");
    let hp = setup_url.strip_prefix("HTTP://").unwrap().to_string();
    let addr: SocketAddr = hp.parse().unwrap();

    // 2. While Companion is open, open standing SSH auth window & approve a plain key (persists to disk).
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        vctx,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert_adb_plain_key_approval(&h, &mut ctrl, vctx);
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 1);

    // 3. Now save a Wi-Fi network AND toggle a setting via the STILL-OPEN Companion portal!
    let net_body = serde_json::json!({
        "id": "slot-1",
        "ssid": "GarageNet",
        "mode": "auto_on_park",
        "auth_type": "wpa_psk",
        "psk": "SuperSecretHomePass123"
    })
    .to_string();
    let post_net = http_raw(
        addr,
        &format!(
            "POST /api/networks HTTP/1.1\r\nHost: {hp}\r\nOrigin: http://{hp}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{net_body}",
            net_body.len()
        ),
    );
    assert!(post_net.starts_with("HTTP/1.1 200"));

    let set_body = r#"{"auto_download_updates":false}"#;
    let post_set = http_raw(
        addr,
        &format!(
            "POST /api/settings HTTP/1.1\r\nHost: {hp}\r\nOrigin: http://{hp}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{set_body}",
            set_body.len()
        ),
    );
    assert!(post_set.starts_with("HTTP/1.1 200"));

    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |c, _| {
        c.config().effective_networks().len() == 1 && !c.config().auto_download_updates
    });

    // Newly approved SSH key & developer_mode MUST survive both in RAM and on disk, and standing sshd stays up!
    assert!(ctrl.config().developer_mode_enabled);
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 1);
    assert_eq!(count_authorized_keys_in_dir(&h.state_dir), 1);
    assert!(ctrl.is_standing_ssh_running());
    let disk = DevSyncConfig::load_from_dir(&h.state_dir).unwrap().unwrap();
    assert!(disk.developer_mode_enabled);
    assert_eq!(disk.effective_networks().len(), 1);
    ctrl.shutdown_all();
}

#[test]
fn eth0_dhcp_supervisor_respects_reverse_carrier_edge_and_exponential_backoff() {
    let dir = TempDirGuard::new("eth0-fsm");
    let sys_eth0 = dir.path().join("eth0");
    let mut sup = Eth0DhcpSupervisor::new();
    let t0 = Instant::now();
    let empty: Vec<(String, Ipv4Addr)> = Vec::new();
    fn mk<'a>(
        now: Instant,
        reverse_active: bool,
        ifaces: &'a [(String, Ipv4Addr)],
    ) -> Eth0PollCtx<'a> {
        Eth0PollCtx {
            enabled_by_env: true,
            developer_mode: true,
            shutting_down: false,
            reverse_active,
            ifaces,
            now,
        }
    }

    const SYNCED_2026: u64 = 1_770_000_000;

    // Absent eth0 -> inert
    assert_eq!(
        sup.evaluate_poll(mk(t0, false, &empty), &sys_eth0, SYNCED_2026),
        Eth0PollAction::None
    );

    // Dongle plugged in DOWN + uncabled: spawns ONCE to bring interface up, then stays 100% inert!
    fs::create_dir_all(&sys_eth0).unwrap();
    fs::write(sys_eth0.join("flags"), "0x1002\n").unwrap();
    assert_eq!(
        sup.evaluate_poll(mk(t0, false, &empty), &sys_eth0, SYNCED_2026),
        Eth0PollAction::DhcpAndMaybeSntp
    );
    fs::write(sys_eth0.join("flags"), "0x1003\n").unwrap();
    fs::write(sys_eth0.join("carrier"), "0\n").unwrap();
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(15), false, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(120), false, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );

    // Reverse suppresses attempts even when carrier rises!
    fs::write(sys_eth0.join("carrier"), "1\n").unwrap();
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(121), true, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );

    // Leaving Reverse sees carrier 0 -> 1 rising edge and triggers immediately!
    let t_rise = t0 + Duration::from_secs(122);
    assert_eq!(
        sup.evaluate_poll(mk(t_rise, false, &empty), &sys_eth0, SYNCED_2026),
        Eth0PollAction::DhcpAndMaybeSntp
    );

    // DHCP-less link backs off 10 s -> 30 s -> 60 s!
    assert_eq!(
        sup.evaluate_poll(
            mk(t_rise + Duration::from_secs(9), false, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );
    let t_r2 = t_rise + Duration::from_secs(10);
    assert_eq!(
        sup.evaluate_poll(mk(t_r2, false, &empty), &sys_eth0, SYNCED_2026),
        Eth0PollAction::DhcpAndMaybeSntp
    );

    assert_eq!(
        sup.evaluate_poll(
            mk(t_r2 + Duration::from_secs(29), false, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );
    let t_r3 = t_r2 + Duration::from_secs(30);
    assert_eq!(
        sup.evaluate_poll(mk(t_r3, false, &empty), &sys_eth0, SYNCED_2026),
        Eth0PollAction::DhcpAndMaybeSntp
    );

    assert_eq!(
        sup.evaluate_poll(
            mk(t_r3 + Duration::from_secs(59), false, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );
    let t_r4 = t_r3 + Duration::from_secs(60);
    assert_eq!(
        sup.evaluate_poll(mk(t_r4, false, &empty), &sys_eth0, SYNCED_2026),
        Eth0PollAction::DhcpAndMaybeSntp
    );

    // Acquiring an IPv4 address stops retries immediately when clock is already valid (>= 2025).
    let bound = vec![("eth0".to_string(), Ipv4Addr::new(10, 20, 30, 40))];
    assert_eq!(
        sup.evaluate_poll(
            mk(t_r4 + Duration::from_secs(100), false, &bound),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );

    // Unplugging & replugging dongle resets DHCP state cleanly.
    fs::remove_dir_all(&sys_eth0).unwrap();
    assert_eq!(
        sup.evaluate_poll(
            mk(t_r4 + Duration::from_secs(101), false, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::None
    );
    fs::create_dir_all(&sys_eth0).unwrap();
    fs::write(sys_eth0.join("flags"), "0x1002\n").unwrap();
    assert_eq!(
        sup.evaluate_poll(
            mk(t_r4 + Duration::from_secs(102), false, &empty),
            &sys_eth0,
            SYNCED_2026
        ),
        Eth0PollAction::DhcpAndMaybeSntp
    );
}

#[test]
fn eth0_dhcp_supervisor_triggers_one_shot_sntp_on_unsynced_bound_lease() {
    let dir = TempDirGuard::new("eth0-sntp");
    let sys_eth0 = dir.path().join("eth0");
    fs::create_dir_all(&sys_eth0).unwrap();
    fs::write(sys_eth0.join("flags"), "0x1003\n").unwrap();
    fs::write(sys_eth0.join("carrier"), "1\n").unwrap();

    let mut sup = Eth0DhcpSupervisor::new();
    let t0 = Instant::now();
    let empty: Vec<(String, Ipv4Addr)> = Vec::new();
    let bound = vec![("eth0".to_string(), Ipv4Addr::new(10, 20, 30, 40))];
    const SYNCED_2026: u64 = 1_770_000_000;
    const UNSYNCED_1970: u64 = 42;
    fn mk<'a>(
        now: Instant,
        reverse_active: bool,
        ifaces: &'a [(String, Ipv4Addr)],
    ) -> Eth0PollCtx<'a> {
        Eth0PollCtx {
            enabled_by_env: true,
            developer_mode: true,
            shutting_down: false,
            reverse_active,
            ifaces,
            now,
        }
    }

    // Valid clock on bound eth0 -> zero SNTP traffic.
    assert_eq!(
        sup.evaluate_poll(mk(t0, false, &bound), &sys_eth0, SYNCED_2026),
        Eth0PollAction::None
    );

    // Reverse suppresses SNTP even on unsynced 1970 clock.
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(1), true, &bound),
            &sys_eth0,
            UNSYNCED_1970
        ),
        Eth0PollAction::None
    );

    // Unsynced clock on bound eth0 triggers SntpOnly strictly ONCE per lease (no offline loop).
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(2), false, &bound),
            &sys_eth0,
            UNSYNCED_1970
        ),
        Eth0PollAction::SntpOnly
    );
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(3), false, &bound),
            &sys_eth0,
            UNSYNCED_1970
        ),
        Eth0PollAction::None
    );

    // Losing IPv4 / unplugging resets lease-scoped SNTP latch cleanly for the next lease.
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(4), false, &empty),
            &sys_eth0,
            UNSYNCED_1970
        ),
        Eth0PollAction::DhcpAndMaybeSntp
    );
    assert_eq!(
        sup.evaluate_poll(
            mk(t0 + Duration::from_secs(5), false, &bound),
            &sys_eth0,
            UNSYNCED_1970
        ),
        Eth0PollAction::SntpOnly
    );

    // Cancelled SNTP (e.g. Reverse preemption) clears the latch for retry, while Timeout keeps it
    // latched so airgapped benches never spin in an NTP retry loop.
    let latch = AtomicBool::new(true);
    crate::supervisor::dev_sync::net_ifaces::record_eth0_sntp_outcome(
        Err(greenlight_sync::SntpError::Timeout),
        &latch,
    );
    assert!(latch.load(Ordering::Acquire));
    crate::supervisor::dev_sync::net_ifaces::record_eth0_sntp_outcome(
        Err(greenlight_sync::SntpError::Cancelled),
        &latch,
    );
    assert!(!latch.load(Ordering::Acquire));
}

#[test]
fn authorize_ssh_window_failure_surfaces_on_row1_without_faking_home_wifi_failure() {
    let mut h = TestHarness::new("row1-err", vec!["wlan0".into()], false, false);
    h.env.sshd_bin = PathBuf::from("/nonexistent/missing-sshd-bin");
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let _ = ctrl.handle_action(
        DevSyncAction::OpenDevSshAuthWindow { duration_secs: 60 },
        vctx,
        Instant::now(),
    );

    let (evts, _, _) = poll_until(&mut ctrl, vctx, Duration::from_secs(2), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if !u.ssh_auth_error.is_empty()
            )
        })
    });
    let err_upd = evts
        .iter()
        .find_map(|k| match k {
            KodoInput::DevLiveSshUpdate(u) if !u.ssh_auth_error.is_empty() => Some(*u),
            _ => None,
        })
        .expect("Row 1 ssh_auth_error emitted when sshd fails");
    assert_eq!(err_upd.state, DevLiveSshState::Off);
    assert!(err_upd.error.is_empty());
    assert_eq!(err_upd.auth_window_remaining_s, 0);
    ctrl.shutdown_all();
}

#[test]
fn qr_companion_selects_concurrent_scan0_for_wlan0_and_prefers_wlan1() {
    struct RecordingScanBackend {
        ops: Mutex<Vec<String>>,
    }
    impl greenlight_sync::WifiScanBackend for RecordingScanBackend {
        fn del_vif(&self, vif: &str) -> Result<(), String> {
            self.ops.lock().unwrap().push(format!("del:{vif}"));
            Ok(())
        }
        fn add_managed_vif(&self, ap: &str, vif: &str) -> Result<(), String> {
            self.ops.lock().unwrap().push(format!("add:{ap}:{vif}"));
            Ok(())
        }
        fn link_up(&self, vif: &str) -> Result<(), String> {
            self.ops.lock().unwrap().push(format!("up:{vif}"));
            Ok(())
        }
        fn link_down(&self, vif: &str) -> Result<(), String> {
            self.ops.lock().unwrap().push(format!("down:{vif}"));
            Ok(())
        }
        fn run_iw_scan(
            &self,
            iface: &str,
            freqs_mhz: &[u16],
            flush: bool,
            _timeout: Duration,
            _cancel: &AtomicBool,
        ) -> Result<String, String> {
            self.ops
                .lock()
                .unwrap()
                .push(format!("scan:{iface}:{}:{flush}", freqs_mhz.len()));
            Ok(
                "BSS aa:bb:cc:dd:ee:01(on scan0)\n\tcapability: ESS Privacy\n\tsignal: -50.00 dBm\n\tSSID: HomeWiFi\n\tRSN:\t * Version: 1\n\t\t * Authentication suites: SAE PSK\nBSS aa:bb:cc:dd:ee:02(on scan0)\n\tcapability: ESS Privacy\n\tsignal: -30.00 dBm\n\tSSID: Mazda3-Test-AP\n"
                    .to_string(),
            )
        }
    }

    let vctx = parked_running();

    // 1. Single-radio wlan0 selects concurrent Multi-Role scan0 directly -> can_scan_wifi=true!
    let be_mr = Arc::new(RecordingScanBackend {
        ops: Mutex::new(Vec::new()),
    });
    let mut h_mr = TestHarness::new("qr-mr-scan0", vec!["wlan0".into()], false, false);
    h_mr.env.wifi_scan_backend =
        Some(Arc::clone(&be_mr) as Arc<dyn greenlight_sync::WifiScanBackend>);
    let mut ctrl_mr = h_mr.build_controller();
    let _ = ctrl_mr.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let url = ctrl_mr.setup_url().expect("MR QR running");
    let hp = url.strip_prefix("HTTP://").unwrap();
    let addr: SocketAddr = hp.parse().unwrap();
    let st = extract_json_body(&http_raw(
        addr,
        &format!("GET /api/state HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(st["can_scan_wifi"], true);
    let scan = extract_json_body(&http_raw(
        addr,
        &format!("GET /api/wifi/scan HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(scan["supported"], true);
    assert_eq!(scan["ssids"], serde_json::json!(["HomeWiFi"]));
    assert_eq!(scan["networks"][0]["security_label"], "WPA3");
    let ops_mr = be_mr.ops.lock().unwrap().clone();
    assert!(ops_mr.contains(&"add:wlan0:scan0".to_string()));
    assert_eq!(
        ops_mr
            .iter()
            .filter(|op| op.as_str() == "scan:scan0:1:true")
            .count(),
        greenlight_sync::CONCURRENT_SCAN_PASSES
            * greenlight_sync::CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len()
    );
    assert_eq!(ops_mr.last().map(String::as_str), Some("del:scan0"));
    ctrl_mr.shutdown_all();

    // 2. Dual-radio (wlan0 + wlan1) STILL prefers dedicated wlan1 directly (0 scan0 VIF ops)!
    let be_dual = Arc::new(RecordingScanBackend {
        ops: Mutex::new(Vec::new()),
    });
    let mut h_dual = TestHarness::new(
        "qr-dual-pref",
        vec!["wlan0".into(), "wlan1".into()],
        false,
        false,
    );
    h_dual.env.wifi_scan_backend =
        Some(Arc::clone(&be_dual) as Arc<dyn greenlight_sync::WifiScanBackend>);
    let mut ctrl_dual = h_dual.build_controller();
    let _ = ctrl_dual.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let url2 = ctrl_dual.setup_url().expect("dual QR running");
    let hp2 = url2.strip_prefix("HTTP://").unwrap();
    let addr2: SocketAddr = hp2.parse().unwrap();
    let scan2 = extract_json_body(&http_raw(
        addr2,
        &format!("GET /api/wifi/scan HTTP/1.1\r\nHost: {hp2}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(scan2["supported"], true);
    assert_eq!(scan2["ssids"], serde_json::json!(["HomeWiFi"]));
    let ops_dual = be_dual.ops.lock().unwrap().clone();
    assert_eq!(ops_dual, vec!["scan:wlan1:0:false".to_string()]);
    ctrl_dual.shutdown_all();

    // 3. No wireless interfaces at all (e.g. simulator/headless host) reports can_scan_wifi=false.
    let h_none = TestHarness::new("qr-no-wlan", Vec::new(), false, false);
    let mut ctrl_none = h_none.build_controller();
    let _ = ctrl_none.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let url3 = ctrl_none.setup_url().expect("no-wlan QR running");
    let hp3 = url3.strip_prefix("HTTP://").unwrap();
    let addr3: SocketAddr = hp3.parse().unwrap();
    let st3 = extract_json_body(&http_raw(
        addr3,
        &format!("GET /api/state HTTP/1.1\r\nHost: {hp3}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(st3["can_scan_wifi"], false);
    ctrl_none.shutdown_all();
}

struct GatedScanBackend {
    timeline: Arc<Mutex<Vec<String>>>,
    scan_entered: Arc<AtomicBool>,
    allow_del_vif: Arc<AtomicBool>,
    in_post_scan_del: Arc<AtomicBool>,
}

impl greenlight_sync::WifiScanBackend for GatedScanBackend {
    fn del_vif(&self, vif: &str) -> Result<(), String> {
        if self.scan_entered.load(Ordering::Acquire) {
            self.in_post_scan_del.store(true, Ordering::Release);
            let dl = Instant::now() + Duration::from_secs(3);
            while !self.allow_del_vif.load(Ordering::Acquire) && Instant::now() < dl {
                thread::sleep(Duration::from_millis(5));
            }
            self.timeline.lock().unwrap().push(format!("del:{vif}"));
        }
        Ok(())
    }
    fn add_managed_vif(&self, ap: &str, vif: &str) -> Result<(), String> {
        self.timeline
            .lock()
            .unwrap()
            .push(format!("add:{ap}:{vif}"));
        Ok(())
    }
    fn link_up(&self, _vif: &str) -> Result<(), String> {
        Ok(())
    }
    fn link_down(&self, _vif: &str) -> Result<(), String> {
        Ok(())
    }
    fn run_iw_scan(
        &self,
        _iface: &str,
        _freqs_mhz: &[u16],
        _flush: bool,
        _timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        self.scan_entered.store(true, Ordering::Release);
        let dl = Instant::now() + Duration::from_secs(3);
        while !cancel.load(Ordering::Acquire) && Instant::now() < dl {
            thread::sleep(Duration::from_millis(5));
        }
        Err("Scan cancelled".to_string())
    }
}

struct GatedScanEnv {
    harness: TestHarness,
    timeline: Arc<Mutex<Vec<String>>>,
    scan_entered: Arc<AtomicBool>,
    allow_del_vif: Arc<AtomicBool>,
    in_post_scan_del: Arc<AtomicBool>,
}

impl GatedScanEnv {
    fn new(tag: &str) -> Self {
        let mut cfg = DevSyncConfig::default();
        cfg.developer_mode_enabled = true;
        cfg.share_diagnostics = true;
        cfg.auto_upload_on_park = true;
        cfg.ensure_device_id().unwrap();
        cfg.upsert_network(slot_wpa("slot-1", "HomeNet", WifiConnectMode::AutoOnPark))
            .unwrap();

        let timeline = Arc::new(Mutex::new(Vec::<String>::new()));
        let scan_entered = Arc::new(AtomicBool::new(false));
        let allow_del_vif = Arc::new(AtomicBool::new(false));
        let in_post_scan_del = Arc::new(AtomicBool::new(false));
        let be = Arc::new(GatedScanBackend {
            timeline: Arc::clone(&timeline),
            scan_entered: Arc::clone(&scan_entered),
            allow_del_vif: Arc::clone(&allow_del_vif),
            in_post_scan_del: Arc::clone(&in_post_scan_del),
        });
        let mut harness = TestHarness::new(tag, vec!["wlan0".into()], false, false);
        harness.save_config(&cfg);
        harness.env.wifi_scan_backend = Some(be);
        let tl_sta = Arc::clone(&timeline);
        harness.env.sta_wifi_scanner = Some(Arc::new(move |iface, _| {
            tl_sta.lock().unwrap().push(format!("sta_scan:{iface}"));
            vec!["HomeNet".to_string()]
        }));
        Self {
            harness,
            timeline,
            scan_entered,
            allow_del_vif,
            in_post_scan_del,
        }
    }

    fn spawn_active_scan(&self, ctrl: &DevSyncController) -> thread::JoinHandle<()> {
        let url = ctrl.setup_url().expect("QR running");
        let hp = url.strip_prefix("HTTP://").unwrap().to_string();
        let addr: SocketAddr = hp.parse().unwrap();
        let req_thread = thread::spawn(move || {
            let _ = http_raw(
                addr,
                &format!("GET /api/wifi/scan HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n"),
            );
        });
        let dl = Instant::now() + Duration::from_secs(2);
        while !self.scan_entered.load(Ordering::Acquire) && Instant::now() < dl {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(self.scan_entered.load(Ordering::Acquire));
        req_thread
    }

    fn wait_in_del_vif(&self) {
        let dl = Instant::now() + Duration::from_secs(2);
        while !self.in_post_scan_del.load(Ordering::Acquire) && Instant::now() < dl {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(self.in_post_scan_del.load(Ordering::Acquire));
    }

    fn assert_del_scan0_before_sta_scan(&self) {
        let tl = self.timeline.lock().unwrap().clone();
        let del_idx = tl.iter().position(|s| s == "del:scan0").expect("del:scan0");
        let sta_idx = tl
            .iter()
            .position(|s| s == "sta_scan:wlan0")
            .expect("sta_scan:wlan0");
        assert!(
            del_idx < sta_idx,
            "del:scan0 must complete strictly before wlan0 STA scan: {tl:?}"
        );
    }
}

#[test]
fn power_hold_waits_for_draining_qr_scan0_teardown_before_wlan0_sta() {
    let g = GatedScanEnv::new("scan0-powerhold-drain");
    let mut ctrl = g.harness.build_controller();
    let running = parked_running();
    let _ = ctrl.poll(running, Instant::now());
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, running, Instant::now());
    let req_t = g.spawn_active_scan(&ctrl);

    let hold_ctx = DevSyncVehicleCtx {
        interlock: VehicleInterlock::Parked,
        awake: false,
        storage: StorageTarget::Installed,
        hal_connected: true,
        power_phase: PowerPhase::PowerHold,
    };
    let t0 = Instant::now();
    let _ = ctrl.poll(hold_ctx, Instant::now());
    assert!(t0.elapsed() < Duration::from_millis(500));
    assert!(matches!(
        ctrl.hold_state(),
        PostDriveHoldState::WaitingDrain { .. }
    ));
    assert!(!ctrl.is_upload_running());

    g.wait_in_del_vif();
    let _ = ctrl.poll(hold_ctx, Instant::now());
    assert!(!ctrl.is_upload_running());
    assert!(g.harness.wifi_ops.lock().unwrap().is_empty());

    g.allow_del_vif.store(true, Ordering::Release);
    let (_, cmds, _) = poll_until(&mut ctrl, hold_ctx, Duration::from_secs(3), |_, o| {
        o.hal_cmds.contains(&HalCommand::PowerHold { hold: false })
    });
    assert!(cmds.contains(&HalCommand::PowerHold { hold: false }));
    let _ = req_t.join();
    g.assert_del_scan0_before_sta_scan();
    ctrl.shutdown_all();
}

#[test]
fn manual_upload_on_single_radio_wlan0_leaves_companion_and_scan0_untouched() {
    let g = GatedScanEnv::new("scan0-manual-no-preempt");
    let mut ctrl = g.harness.build_controller();
    let running = parked_running();
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, running, Instant::now());
    let req_t = g.spawn_active_scan(&ctrl);

    let out = ctrl.handle_action(DevSyncAction::TriggerDevUploadNow, running, Instant::now());
    assert!(out.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevUploadStatusUpdate(u) if u.state == DevUploadState::Failed
    )));
    assert!(!ctrl.is_upload_running());
    assert!(ctrl.is_qr_running());
    assert_eq!(ctrl.wlan0_state(), Wlan0RadioTag::ApCompanion);
    assert!(
        !g.timeline
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "sta_scan:wlan0")
    );
    assert!(g.harness.wifi_ops.lock().unwrap().is_empty());

    g.allow_del_vif.store(true, Ordering::Release);
    let _ = req_t.join();
    ctrl.shutdown_all();
}

#[test]
fn prior_draining_qr_and_live_ssh_preempt_drain_scan0_off_thread_before_wlan0_sta() {
    let g = GatedScanEnv::new("scan0-ssh-handoff");
    let mut ctrl = g.harness.build_controller();
    let running = parked_running();

    // 1. Stop QR while scan0 is still tearing down, then immediately start Live SSH on wlan0:
    // the prior draining_qr handle is adopted off-thread so Live SSH succeeds without a spurious
    // retry error AND strictly waits for del:scan0 before touching wlan0!
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, running, Instant::now());
    let req_t1 = g.spawn_active_scan(&ctrl);
    let _ = ctrl.handle_action(DevSyncAction::StopDevWifiSetup, running, Instant::now());
    g.wait_in_del_vif();

    let t_ssh = Instant::now();
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        running,
        Instant::now(),
    );
    assert!(t_ssh.elapsed() < Duration::from_millis(500));
    assert!(ctrl.is_live_ssh_running());
    thread::sleep(Duration::from_millis(40));
    assert!(
        !g.timeline
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "sta_scan:wlan0")
    );
    assert!(g.harness.wifi_ops.lock().unwrap().is_empty());

    g.allow_del_vif.store(true, Ordering::Release);
    let (ssh_evts, _, _) = poll_until(&mut ctrl, running, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    assert!(ssh_evts.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
    )));
    let _ = req_t1.join();
    g.assert_del_scan0_before_sta_scan();

    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: false },
        running,
        Instant::now(),
    );
    let _ = poll_until(&mut ctrl, running, Duration::from_secs(2), |c, _| {
        c.wlan0_state() == Wlan0RadioTag::ApIdle
    });

    // 2. Live SSH preempting active ApCompanion drains scan0 off-thread before touching wlan0.
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, running, Instant::now());
    assert!(ctrl.is_qr_running());
    g.timeline.lock().unwrap().clear();
    g.scan_entered.store(false, Ordering::Release);
    g.allow_del_vif.store(false, Ordering::Release);
    g.in_post_scan_del.store(false, Ordering::Release);
    let req_t2 = g.spawn_active_scan(&ctrl);

    let t0 = Instant::now();
    let _ = ctrl.handle_action(
        DevSyncAction::SetDevLiveSshDebug { enabled: true },
        running,
        Instant::now(),
    );
    assert!(t0.elapsed() < Duration::from_millis(500));
    assert!(ctrl.is_live_ssh_running());
    g.wait_in_del_vif();
    thread::sleep(Duration::from_millis(40));
    assert!(
        !g.timeline
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "sta_scan:wlan0")
    );

    g.allow_del_vif.store(true, Ordering::Release);
    let (evts, _, _) = poll_until(&mut ctrl, running, Duration::from_secs(3), |_, o| {
        o.kodo_inputs.iter().any(|k| {
            matches!(
                k,
                KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
            )
        })
    });
    assert!(evts.iter().any(|k| matches!(
        k,
        KodoInput::DevLiveSshUpdate(u) if u.state == DevLiveSshState::Active
    )));
    let _ = req_t2.join();
    g.assert_del_scan0_before_sta_scan();
    ctrl.shutdown_all();
}

#[test]
fn manual_authorized_keys_drop_and_delete_drive_standing_ssh_and_kodo_count() {
    let h = TestHarness::new("manual-ak", vec!["wlan0".into()], false, false);
    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    h.save_config(&cfg);

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let t0 = Instant::now();
    let _ = ctrl.poll(vctx, t0);
    assert!(!ctrl.is_standing_ssh_running());
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 0);

    // Manually drop a native OpenSSH authorized_keys file (comments + plain key + custom principals CA)
    let k1 = Ed25519SigningKey::from_seed([0xa1; 32]);
    let mut b1 = Vec::new();
    ssh_wire_string(&mut b1, b"ssh-ed25519");
    ssh_wire_string(&mut b1, &k1.public_key().0);
    let k2 = Ed25519SigningKey::from_seed([0xa2; 32]);
    let mut b2 = Vec::new();
    ssh_wire_string(&mut b2, b"ssh-ed25519");
    ssh_wire_string(&mut b2, &k2.public_key().0);

    let auth_file = authorized_keys_path(&h.state_dir);
    let manual_content = format!(
        "# user managed keys\n\nssh-ed25519 {} alex@laptop\ncert-authority,principals=\"alex,root\" ssh-ed25519 {} home-ca\n",
        base64_encode(&b1),
        base64_encode(&b2),
    );
    fs::write(&auth_file, &manual_content).unwrap();

    // Advance >= 1 s so 1 Hz poll picks up the manually dropped file, updates Kodo, & starts sshd
    let t1 = t0 + Duration::from_secs(2);
    let out1 = ctrl.poll(vctx, t1);
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 2);
    assert!(out1.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevSyncConfigSnapshot(s) if s.trusted_ssh_count == 2 && s.ssh_configured
    )));
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert!(ctrl.is_standing_ssh_ready());
    assert_eq!(fs::read_to_string(&auth_file).unwrap(), manual_content);

    // Manually deleting `<state_dir>/authorized_keys` stops standing sshd on the next 1 Hz poll
    fs::remove_file(&auth_file).unwrap();
    let t2 = Instant::now() + Duration::from_secs(5);
    let out2 = ctrl.poll(vctx, t2);
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 0);
    assert!(!ctrl.is_standing_ssh_running());
    assert!(out2.kodo_inputs.iter().any(|k| matches!(
        k,
        KodoInput::DevSyncConfigSnapshot(s) if s.trusted_ssh_count == 0 && !s.ssh_configured
    )));
    ctrl.shutdown_all();
}

#[test]
fn legacy_dev_sync_json_ssh_keys_migrate_once_into_authorized_keys() {
    let h = TestHarness::new("legacy-mig", vec!["wlan0".into()], false, false);
    let k1 = Ed25519SigningKey::from_seed([0xb1; 32]);
    let mut b1 = Vec::new();
    ssh_wire_string(&mut b1, b"ssh-ed25519");
    ssh_wire_string(&mut b1, &k1.public_key().0);
    let ca1 = Ed25519SigningKey::from_seed([0xb2; 32]);
    let mut cb1 = Vec::new();
    ssh_wire_string(&mut cb1, b"ssh-ed25519");
    ssh_wire_string(&mut cb1, &ca1.public_key().0);

    let key_line = format!("ssh-ed25519 {} legacy@mac", base64_encode(&b1));
    let ca_line = format!("ssh-ed25519 {} legacy-ca", base64_encode(&cb1));
    let legacy_json = serde_json::json!({
        "developer_mode_enabled": true,
        "ssh_authorized_keys": [key_line],
        "ssh_trusted_user_ca_keys": [ca_line],
    })
    .to_string();
    fs::write(h.state_dir.join("dev-sync.json"), legacy_json).unwrap();

    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let _ = poll_until(&mut ctrl, vctx, Duration::from_secs(3), |c, _| {
        c.is_standing_ssh_ready()
    });
    assert_eq!(ctrl.config_snapshot().trusted_ssh_count, 2);

    let auth_file = authorized_keys_path(&h.state_dir);
    let migrated = fs::read_to_string(&auth_file).unwrap();
    assert!(migrated.contains(&format!("ssh-ed25519 {} legacy@mac\n", base64_encode(&b1))));
    assert!(migrated.contains(&format!(
        "cert-authority,principals=\"root\" ssh-ed25519 {}\n",
        base64_encode(&cb1)
    )));
    let cleaned_json = fs::read_to_string(h.state_dir.join("dev-sync.json")).unwrap();
    assert!(!cleaned_json.contains("ssh_authorized_keys"));
    assert!(!cleaned_json.contains("ssh_trusted_user_ca_keys"));
    ctrl.shutdown_all();

    // Deleting `<state_dir>/authorized_keys` stays deleted on reboot (legacy arrays were stripped!)
    fs::remove_file(&auth_file).unwrap();
    let mut ctrl2 = h.build_controller();
    let _ = ctrl2.poll(vctx, Instant::now());
    assert_eq!(ctrl2.config_snapshot().trusted_ssh_count, 0);
    assert!(!ctrl2.is_standing_ssh_running());
    assert!(!auth_file.exists());
    ctrl2.shutdown_all();
}

#[test]
fn hal_bridge_apply_staged_resolves_only_on_deferred_ack_and_fails_on_disconnect() {
    use crate::mzd_adapter::MzdGuestClient;
    use crate::supervisor::dev_sync::ApplyStagedUpdateRequest;
    use crate::supervisor::hal_bridge::HalBridge;
    use greenlight_sync::ApplyStagedUpdateError;
    use mzd_protocol::{AckStatus, HAL_SOCK_FILE, HalAck, HalServer, UsbUpdateMode};
    use std::sync::mpsc;

    let td = TempDirGuard::new("hal-staged-ack");
    let hal_srv = HalServer::bind(&td.path().join(HAL_SOCK_FILE)).unwrap();
    let mut client = MzdGuestClient::new(td.path());
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    let dl = Instant::now() + Duration::from_secs(2);
    let _srv_conn = loop {
        if let Ok(Some(c)) = hal_srv.accept_nonblocking() {
            break c;
        }
        assert!(Instant::now() < dl, "timed out accepting HalServer conn");
        thread::sleep(Duration::from_millis(2));
    };
    let mut bridge = HalBridge::from_client_for_test(client);
    let mut engine = KodoEngine::new();

    // 1. `mode = None` fails closed immediately without queuing any ACK.
    let (tx0, rx0) = mpsc::sync_channel(1);
    assert!(
        bridge
            .request_apply_staged_update(None, ApplyStagedUpdateRequest::new(Some(tx0)))
            .is_err()
    );
    assert!(matches!(
        rx0.try_recv(),
        Ok(Err(ApplyStagedUpdateError::Unavailable(_)))
    ));

    // 2. Live dispatch defers resolution strictly until matching HalFrame::Ack(Ok).
    let (tx1, rx1) = mpsc::sync_channel(1);
    let cmd_id = bridge
        .request_apply_staged_update(
            Some(UsbUpdateMode::Install),
            ApplyStagedUpdateRequest::new(Some(tx1)),
        )
        .unwrap();
    assert!(
        rx1.try_recv().is_err(),
        "must not resolve before HalFrame::Ack arrives"
    );

    // Second concurrent request while verifying is rejected immediately.
    let (tx_dup, rx_dup) = mpsc::sync_channel(1);
    assert!(
        bridge
            .request_apply_staged_update(
                Some(UsbUpdateMode::Install),
                ApplyStagedUpdateRequest::new(Some(tx_dup)),
            )
            .is_err()
    );
    assert!(matches!(
        rx_dup.try_recv(),
        Ok(Err(ApplyStagedUpdateError::Unavailable(_)))
    ));

    // Unrelated ACK ID must not resolve pending apply_staged.
    bridge.handle_lifecycle_ack(
        cmd_id.wrapping_add(1),
        &HalAck {
            status: AckStatus::Ok,
            persisted: false,
            detail: "unrelated".to_string(),
        },
        false,
        &mut engine,
    );
    assert!(rx1.try_recv().is_err());

    // Matching Ok ACK with real Layer-1 mzdd prose resolves cleanly as Ok(()).
    bridge.handle_lifecycle_ack(
        cmd_id,
        &HalAck {
            status: AckStatus::Ok,
            persisted: true,
            detail: "staged update verified and armed; rebooting".to_string(),
        },
        false,
        &mut engine,
    );
    assert_eq!(rx1.try_recv().unwrap(), Ok(()));

    // 3. Matching BlockedByInterlock ACK fails closed with Unavailable.
    let (tx2, rx2) = mpsc::sync_channel(1);
    let cmd_id2 = bridge
        .request_apply_staged_update(
            Some(UsbUpdateMode::Install),
            ApplyStagedUpdateRequest::new(Some(tx2)),
        )
        .unwrap();
    bridge.handle_lifecycle_ack(
        cmd_id2,
        &HalAck {
            status: AckStatus::BlockedByInterlock,
            persisted: false,
            detail: "vehicle moving".to_string(),
        },
        false,
        &mut engine,
    );
    assert_eq!(
        rx2.try_recv().unwrap(),
        Err(ApplyStagedUpdateError::Unavailable(
            "vehicle moving".to_string()
        ))
    );

    // 4. HAL disconnect (`fail_pending_apply_staged`) fails closed immediately.
    let (tx3, rx3) = mpsc::sync_channel(1);
    let _cmd_id3 = bridge
        .request_apply_staged_update(
            Some(UsbUpdateMode::Install),
            ApplyStagedUpdateRequest::new(Some(tx3)),
        )
        .unwrap();
    bridge.fail_pending_apply_staged("Mazda HAL disconnected");
    assert_eq!(
        rx3.try_recv().unwrap(),
        Err(ApplyStagedUpdateError::Unavailable(
            "Mazda HAL disconnected".to_string()
        ))
    );
}

#[test]
fn companion_update_policy_gates_live_usb_and_routes_synchronous_apply_trigger() {
    let mut h = TestHarness::new("comp-upd-sync", vec!["wlan0".into()], false, false);
    h.env.staged_update_supported = true;
    fs::write(
        h.env
            .mzd_persist_dir
            .join(greenlight_sync::LAST_BOOT_ERROR_FILENAME),
        "error_code=E_VERIFY\nerror_detail=bad bundle\n",
    )
    .unwrap();

    // Live-USB Try disables update install even when staged_update_supported is true.
    let mut live_vctx = parked_running();
    live_vctx.storage = StorageTarget::LiveUsbTry;
    let mut ctrl_live = h.build_controller();
    let _ = ctrl_live.handle_action(DevSyncAction::StartDevWifiSetup, live_vctx, Instant::now());
    let live_addr: SocketAddr = ctrl_live
        .setup_url()
        .unwrap()
        .strip_prefix("HTTP://")
        .unwrap()
        .parse()
        .unwrap();
    let resp_live = http_raw(
        live_addr,
        &format!("GET /api/state HTTP/1.1\r\nHost: {live_addr}\r\nConnection: close\r\n\r\n"),
    );
    assert!(resp_live.starts_with("HTTP/1.1 200 OK"));
    assert!(resp_live.contains("\"can_install_update\":false"));
    assert!(resp_live.contains("E_VERIFY"));
    ctrl_live.shutdown_all();

    // Installed + parked + HAL online accepts upload and cancels immediately on Reverse.
    let mut ctrl = h.build_controller();
    let vctx = parked_running();
    let _ = ctrl.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let addr: SocketAddr = ctrl
        .setup_url()
        .unwrap()
        .strip_prefix("HTTP://")
        .unwrap()
        .parse()
        .unwrap();

    let resp_inst = http_raw(
        addr,
        &format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
    );
    assert!(resp_inst.starts_with("HTTP/1.1 200 OK"));
    assert!(resp_inst.contains("\"can_install_update\":true"));

    // Build a valid minimal update .zip using the standard `zip` crate.
    let mut cur = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut cur);
        zw.start_file("cmu-boot.toml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zw.write_all(b"schema = 1\nversion = \"2.0.1\"\n").unwrap();
        zw.finish().unwrap();
    }
    let zip_bytes = cur.into_inner();
    let mut raw_post = format!(
        "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        zip_bytes.len()
    )
    .into_bytes();
    raw_post.extend_from_slice(&zip_bytes);

    // 1. Synchronous trigger blocks HTTP until supervisor resolves with Ok -> 200 OK, even when
    //    a concurrent Reboot shutdown cancels the QR server immediately afterward (no lost Ack(Ok)).
    let post1 = raw_post.clone();
    let t1 = thread::spawn(move || {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&post1).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let mut pending = None;
    let dl = Instant::now() + Duration::from_secs(3);
    while pending.is_none() && Instant::now() < dl {
        let out = ctrl.poll(vctx, Instant::now());
        if out.apply_staged_update.is_some() {
            pending = out.apply_staged_update;
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }
    let req = pending.expect("supervisor must receive ApplyStagedUpdateRequest");
    assert!(
        !t1.is_finished(),
        "HTTP must wait for supervisor resolution"
    );
    req.resolve(Ok(()));
    let _ = ctrl.on_shutdown_requested(ShutdownReason::User);
    let resp1 = t1.join().unwrap();
    assert!(resp1.starts_with("HTTP/1.1 200 OK"));
    assert!(resp1.contains("\"rebooting\":true"));
    assert!(!resp1.contains("\"version\""));
    ctrl.shutdown_all();

    // 2. Shifting to Reverse while awaiting Layer-1 cancels Companion HTTP immediately with 409.
    let mut ctrl2 = h.build_controller();
    let _ = ctrl2.handle_action(DevSyncAction::StartDevWifiSetup, vctx, Instant::now());
    let addr2: SocketAddr = ctrl2
        .setup_url()
        .unwrap()
        .strip_prefix("HTTP://")
        .unwrap()
        .parse()
        .unwrap();
    let mut raw_post2 = format!(
        "POST /api/update HTTP/1.1\r\nHost: {addr2}\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        zip_bytes.len()
    )
    .into_bytes();
    raw_post2.extend_from_slice(&zip_bytes);
    let t2 = thread::spawn(move || {
        let mut s = std::net::TcpStream::connect(addr2).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&raw_post2).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let mut pending2 = None;
    let dl2 = Instant::now() + Duration::from_secs(3);
    while pending2.is_none() && Instant::now() < dl2 {
        let out = ctrl2.poll(vctx, Instant::now());
        if out.apply_staged_update.is_some() {
            pending2 = out.apply_staged_update;
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }
    let _held_req = pending2.expect("second ApplyStagedUpdateRequest");
    let mut rev_ctx = vctx;
    rev_ctx.interlock = VehicleInterlock::Reverse;
    let _ = ctrl2.poll(rev_ctx, Instant::now());
    let resp2 = t2.join().unwrap();
    assert!(resp2.starts_with("HTTP/1.1 409 Conflict"));
    assert!(resp2.contains("System update cancelled before Layer-1 confirmed"));
    ctrl2.shutdown_all();
}
