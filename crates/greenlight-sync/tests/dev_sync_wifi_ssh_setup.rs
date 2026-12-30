// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for dual-radio per-interface AP/STA controller, Linux firewall & EROFS
//! udhcpc rule builders, OpenSSH Ed25519 keygen & `SshDebugManager`, and parked iPhone QR setup server.

use greenlight_sync::{
    CARPLAY_AP_IP, DevSyncConfig, Ed25519SigningKey, HomeWifiProfile, MockWifiPlatform,
    SetupServerConfig, SetupServerHandle, SshDebugConfig, SshDebugManager, SshError,
    StaFirewallPolicy, WifiOp, WifiStaController, build_sta_in_rules, build_sta_out_rules,
    detect_wlan_ifaces_at, format_openssh_ed25519_public, generate_openssh_ed25519_keypair,
    render_erofs_udhcpc_script, render_sshd_config, select_sta_iface,
};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gl-sync-net-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_ed25519_key(seed_byte: u8, comment: &str) -> String {
    let sk = Ed25519SigningKey::from_seed([seed_byte; 32]);
    format_openssh_ed25519_public(&sk.public_key(), comment)
}

fn raw_http_exchange(addr: SocketAddr, request: &str) -> (u16, String) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let status = resp
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, resp)
}

#[test]
fn dual_radio_sta_controller_leaves_ap_untouched_and_acc_off_forces_internal_wlan0() {
    let dual = vec!["wlan0".to_string(), "wlan1".to_string()];
    let single = vec!["wlan0".to_string()];

    // Parked ACC-ON selects secondary USB dongle wlan1; ACC-OFF ALWAYS forces internal wlan0
    assert_eq!(select_sta_iface("wlan0", &dual, false), "wlan1");
    assert_eq!(select_sta_iface("wlan0", &dual, true), "wlan0");
    assert_eq!(select_sta_iface("wlan0", &single, false), "wlan0");

    // Sysfs wireless interface detection
    let td = TempDir::new("sysnet");
    fs::create_dir_all(td.path().join("lo")).unwrap();
    fs::create_dir_all(td.path().join("eth0")).unwrap();
    fs::create_dir_all(td.path().join("wlan0")).unwrap();
    fs::create_dir_all(td.path().join("wlan1")).unwrap();
    fs::create_dir_all(td.path().join("wlp2s0/wireless")).unwrap();
    assert_eq!(
        detect_wlan_ifaces_at(td.path()),
        vec!["wlan0", "wlan1", "wlp2s0"]
    );

    // Dual-radio STA on wlan1 MUST NOT stop or restore CarPlay AP on wlan0
    let mut ctrl = WifiStaController::new(MockWifiPlatform::default()).with_ap_iface("wlan0");
    let profile = HomeWifiProfile::new("HomeNet", "StrongPassphrase123", "wlan1");
    let policy = StaFirewallPolicy {
        lan_upload_target: Some((Ipv4Addr::new(192, 168, 1, 50), 8788)),
        ssh_inbound_port: None,
    };
    let lease = ctrl
        .connect_sta_with_policy(&profile, policy.clone())
        .unwrap();
    assert_eq!(lease.iface, "wlan1");
    assert_eq!(ctrl.platform().firewall_policy, policy);

    ctrl.set_ssh_inbound(Some(2222)).unwrap();
    assert_eq!(ctrl.platform().firewall_policy.ssh_inbound_port, Some(2222));
    ctrl.set_ssh_inbound(None).unwrap();
    assert_eq!(ctrl.platform().firewall_policy.ssh_inbound_port, None);

    ctrl.teardown_and_restore_ap().unwrap();
    let ops = &ctrl.platform().ops;
    assert!(
        !ops.iter()
            .any(|op| matches!(op, WifiOp::StopApServices(_) | WifiOp::RestoreApMode(_))),
        "dual-radio wlan1 STA must never pause or restore wlan0 CarPlay AP"
    );
    assert!(ops.contains(&WifiOp::SwitchToManaged("wlan1".into())));
    assert!(ops.contains(&WifiOp::ApplyFirewallAndDropIpv6Ra("wlan1".into())));
    assert!(ops.contains(&WifiOp::SetSshInbound {
        iface: "wlan1".into(),
        port: Some(2222),
    }));
    assert!(ops.contains(&WifiOp::SetSshInbound {
        iface: "wlan1".into(),
        port: None,
    }));

    // Single-radio STA on wlan0 MUST pause AP on connect and restore AP on teardown
    let mut single_ctrl =
        WifiStaController::new(MockWifiPlatform::default()).with_ap_iface("wlan0");
    let wlan0_profile = HomeWifiProfile::new("HomeNet", "StrongPassphrase123", "wlan0");
    single_ctrl.connect_sta(&wlan0_profile).unwrap();
    single_ctrl.teardown_and_restore_ap().unwrap();
    assert!(
        single_ctrl
            .platform()
            .ops
            .contains(&WifiOp::StopApServices("wlan0".into()))
    );
    assert!(
        single_ctrl
            .platform()
            .ops
            .contains(&WifiOp::RestoreApMode("wlan0".into()))
    );
}

#[test]
fn linux_firewall_rule_builders_and_erofs_udhcpc_script_enforce_hardening() {
    // GREENLIGHT_STA_IN: SSH closed by default, open strictly for configured port, port 0 rejected
    let in_default = build_sta_in_rules(None).unwrap();
    assert!(!in_default.iter().any(|r| r.contains(&"22".to_string())));
    assert_eq!(
        in_default.last().unwrap(),
        &vec!["-A", "GREENLIGHT_STA_IN", "-j", "DROP"]
    );

    let in_ssh = build_sta_in_rules(Some(2222)).unwrap();
    assert!(in_ssh.iter().any(|r| r
        == &vec![
            "-A",
            "GREENLIGHT_STA_IN",
            "-p",
            "tcp",
            "--dport",
            "2222",
            "-j",
            "ACCEPT"
        ]));
    assert_eq!(
        in_ssh.last().unwrap(),
        &vec!["-A", "GREENLIGHT_STA_IN", "-j", "DROP"]
    );
    assert!(build_sta_in_rules(Some(0)).is_err());

    // GREENLIGHT_STA_OUT: TCP 443 always allowed; LAN target added strictly for validated RFC1918
    let out_https = build_sta_out_rules(None).unwrap();
    assert!(out_https.iter().any(|r| r.contains(&"443".to_string())));
    assert!(!out_https.iter().any(|r| r.contains(&"-d".to_string())));

    let out_lan = build_sta_out_rules(Some((Ipv4Addr::new(10, 0, 0, 50), 8788))).unwrap();
    assert!(out_lan.iter().any(|r| {
        r == &vec![
            "-A",
            "GREENLIGHT_STA_OUT",
            "-d",
            "10.0.0.50",
            "-p",
            "tcp",
            "--dport",
            "8788",
            "-j",
            "ACCEPT",
        ]
    }));

    // Reject non-RFC1918, CarPlay AP IP, or port 0 in firewall builder
    assert!(build_sta_out_rules(Some((Ipv4Addr::LOCALHOST, 8788))).is_err());
    assert!(build_sta_out_rules(Some((Ipv4Addr::new(8, 8, 8, 8), 8788))).is_err());
    assert!(build_sta_out_rules(Some((CARPLAY_AP_IP, 8790))).is_err());
    assert!(build_sta_out_rules(Some((Ipv4Addr::new(10, 0, 0, 50), 0))).is_err());

    // EROFS udhcpc script writes strictly to /run/mzd-init/resolv.conf, never /etc/resolv.conf
    let script = render_erofs_udhcpc_script("/run/mzd-init/resolv.conf").unwrap();
    assert!(script.contains("RESOLV_DST='/run/mzd-init/resolv.conf'"));
    assert!(!script.contains("/etc/resolv.conf"));
    assert!(render_erofs_udhcpc_script("/run/mzd-init/resolv.conf;id").is_err());
}

#[test]
fn openssh_ed25519_keygen_sshd_config_and_manager_lifecycle() {
    let td = TempDir::new("ssh");
    let key_file = td.path().join("host_ed25519");
    let (pem, pub_line) = generate_openssh_ed25519_keypair("greenlight-host").unwrap();
    assert!(pem.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
    assert!(pem.ends_with("-----END OPENSSH PRIVATE KEY-----\n"));
    assert!(pub_line.starts_with("ssh-ed25519 "));

    fs::write(&key_file, &pem).unwrap();
    fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();

    // Cross-verify our pure-Rust OpenSSH PEM against system `ssh-keygen -y -f` when available.
    if let Ok(out) = Command::new("ssh-keygen")
        .args(["-y", "-f"])
        .arg(&key_file)
        .output()
        && out.status.success()
    {
        let derived = String::from_utf8(out.stdout).unwrap();
        let expected_blob = pub_line.split_whitespace().nth(1).unwrap();
        let actual_blob = derived.split_whitespace().nth(1).unwrap();
        assert_eq!(
            actual_blob, expected_blob,
            "ssh-keygen must derive exact same Ed25519 pubkey"
        );
    }

    // sshd_config refuses 0.0.0.0 and CarPlay AP 192.168.100.1
    assert!(
        render_sshd_config(
            Ipv4Addr::UNSPECIFIED,
            22,
            Path::new("/run/greenlight/ssh/host"),
            Path::new("/run/greenlight/ssh/auth"),
            None,
            Path::new("/run/greenlight/ssh/sshd.pid"),
            Some(Path::new("/usr/bin/greenlight-sync")),
        )
        .is_err()
    );
    assert!(
        render_sshd_config(
            CARPLAY_AP_IP,
            22,
            Path::new("/run/greenlight/ssh/host"),
            Path::new("/run/greenlight/ssh/auth"),
            None,
            Path::new("/run/greenlight/ssh/sshd.pid"),
            Some(Path::new("/usr/bin/greenlight-sync")),
        )
        .is_err()
    );

    // Valid sshd_config with AuthorizedKeysFile, TrustedUserCAKeys, and AuthorizedKeysCommand
    let conf = render_sshd_config(
        Ipv4Addr::new(192, 168, 1, 42),
        22,
        Path::new("/run/greenlight/ssh/ssh_host_ed25519_key"),
        Path::new("/run/greenlight/ssh/authorized_keys"),
        Some(Path::new("/run/greenlight/ssh/trusted_user_ca_keys")),
        Path::new("/run/greenlight/ssh/sshd.pid"),
        Some(Path::new("/usr/bin/greenlight-sync")),
    )
    .unwrap();
    assert!(conf.contains("ListenAddress 192.168.1.42:22\n"));
    assert!(!conf.contains("0.0.0.0"));
    assert!(conf.contains("PasswordAuthentication no\n"));
    assert!(conf.contains("KbdInteractiveAuthentication no\n"));
    assert!(conf.contains("PermitRootLogin prohibit-password\n"));
    assert!(conf.contains("PubkeyAuthentication yes\n"));
    assert!(conf.contains("AuthorizedKeysFile /run/greenlight/ssh/authorized_keys\n"));
    assert!(conf.contains("TrustedUserCAKeys /run/greenlight/ssh/trusted_user_ca_keys\n"));
    assert!(conf.contains("AuthorizedKeysCommand /usr/bin/greenlight-sync ssh-auth %u %t %k %f\n"));
    assert!(conf.contains("AuthorizedKeysCommandUser root\n"));
    assert!(!conf.contains("UsePAM"));
    assert!(conf.contains("AllowAgentForwarding no\n"));
    assert!(conf.contains("AllowTcpForwarding no\n"));
    assert!(conf.contains("X11Forwarding no\n"));
    assert!(conf.contains("PermitTunnel no\n"));
    assert!(conf.contains("PermitUserEnvironment no\n"));
    assert!(conf.contains("AuthorizedPrincipalsFile none\n"));
    assert!(conf.contains("Subsystem sftp internal-sftp\n"));
}

#[test]
fn ssh_debug_manager_lifecycle_enforces_0600_files_firewall_and_teardown() {
    let td = TempDir::new("ssh-mgr");
    // Static-only SshDebugManager (allow_interactive_auth=false) fails closed with zero keys/CAs
    let runtime_dir = td.path().join("ssh-run");
    let fake_sshd = td.path().join("fake-sshd.sh");
    fs::write(&fake_sshd, "#!/bin/sh\ntrap 'exit 0' TERM INT\nsleep 30\n").unwrap();
    fs::set_permissions(&fake_sshd, fs::Permissions::from_mode(0o755)).unwrap();

    let mut static_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir: runtime_dir.clone(),
        host_key_path: runtime_dir.join("ssh_host_ed25519_key"),
        sshd_bin: fake_sshd.clone(),
        auth_command_bin: PathBuf::from("/usr/bin/greenlight-sync"),
        allow_interactive_auth: false,
        port: 22,
        ..SshDebugConfig::default()
    });
    let mut mock_plat = MockWifiPlatform::default();
    assert!(matches!(
        static_mgr.start(
            "wlan1",
            Ipv4Addr::new(192, 168, 1, 42),
            &[],
            &[],
            &mut mock_plat
        ),
        Err(SshError::InvalidConfig(_))
    ));

    // Interactive ADB-style manager (allow_interactive_auth=true) plumbs custom port cleanly
    let mut mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir: runtime_dir.clone(),
        host_key_path: runtime_dir.join("ssh_host_ed25519_key"),
        sshd_bin: fake_sshd.clone(),
        auth_command_bin: PathBuf::from("/usr/bin/greenlight-sync"),
        allow_interactive_auth: true,
        port: 2222,
        ..SshDebugConfig::default()
    });

    // Start with authorized key + OpenSSH User CA key -> opens TCP 2222, writes 0600 files, tears down cleanly
    let auth_key = sample_ed25519_key(0x51, "dev@mac");
    let ca_key = sample_ed25519_key(0x52, "ca@lab");
    let prepared = mgr
        .start(
            "wlan1",
            Ipv4Addr::new(192, 168, 1, 42),
            std::slice::from_ref(&auth_key),
            std::slice::from_ref(&ca_key),
            &mut mock_plat,
        )
        .unwrap()
        .clone();
    assert!(mgr.is_running());
    assert_eq!(
        fs::metadata(&prepared.sshd_config_path).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&prepared.authorized_keys_path).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&prepared.host_key_path).unwrap().mode() & 0o777,
        0o600
    );
    assert!(prepared.trusted_ca_keys_path.as_ref().unwrap().exists());
    assert!(mock_plat.ops.contains(&WifiOp::SetSshInbound {
        iface: "wlan1".into(),
        port: Some(2222),
    }));

    mgr.stop(&mut mock_plat).unwrap();
    assert!(!mgr.is_running());
    assert!(!prepared.sshd_config_path.exists());
    assert!(!prepared.authorized_keys_path.exists());
    assert!(!prepared.host_key_path.exists());
    assert!(!prepared.trusted_ca_keys_path.unwrap().exists());
    assert!(mock_plat.ops.contains(&WifiOp::SetSshInbound {
        iface: "wlan1".into(),
        port: None,
    }));

    // Rollback on firewall failure clears active_iface so subsequent stop() is a clean no-op
    let mut fail_plat = MockWifiPlatform {
        fail_ssh_inbound: Some("iptables failed".to_string()),
        ..MockWifiPlatform::default()
    };
    let mut rollback_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir: runtime_dir.clone(),
        host_key_path: runtime_dir.join("ssh_host_ed25519_key"),
        sshd_bin: fake_sshd,
        auth_command_bin: PathBuf::from("/usr/bin/greenlight-sync"),
        allow_interactive_auth: true,
        port: 2222,
        ..SshDebugConfig::default()
    });
    assert!(matches!(
        rollback_mgr.start(
            "wlan1",
            Ipv4Addr::new(192, 168, 1, 42),
            std::slice::from_ref(&auth_key),
            &[],
            &mut fail_plat,
        ),
        Err(SshError::Firewall(_))
    ));
    let ops_after_fail = fail_plat.ops.len();
    rollback_mgr.stop(&mut fail_plat).unwrap();
    assert_eq!(fail_plat.ops.len(), ops_after_fail);
}

#[test]
fn setup_server_enforces_token_pin_validation_and_immediate_shutdown() {
    let loopback_zero = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let mut initial = DevSyncConfig::default();
    initial.developer_mode_enabled = true;
    initial.auto_upload_on_park = false;
    initial.wifi_ssid = Some("OldNet".to_string());
    initial.wifi_psk = Some("OldSecretPass123".to_string());

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: Duration::from_secs(30),
            initial_config: initial,
            require_pin: false,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let tok = srv.token().to_string();

    // Debug redacts token and pin
    let dbg = format!("{srv:?}");
    assert!(!dbg.contains(&tok));
    assert!(!dbg.contains(srv.pin()));

    // 1. Missing or wrong token rejected with 403
    let (st_missing, _) = raw_http_exchange(addr, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert_eq!(st_missing, 403);
    let (st_wrong, _) = raw_http_exchange(
        addr,
        "GET /?token=0000000000000000 HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert_eq!(st_wrong, 403);

    // 2. Valid token returns mobile Safari form WITHOUT leaking existing PSK
    let (st_get, body_get) = raw_http_exchange(
        addr,
        &format!("GET /?token={tok} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
    );
    assert_eq!(st_get, 200);
    assert!(body_get.contains("Greenlight Developer Setup"));
    assert!(body_get.contains("OldNet"));
    assert!(!body_get.contains("OldSecretPass123"));

    // 3. Invalid POST rejected with 400 (keeps server alive)
    let bad_body = format!(
        "token={tok}&wifi_ssid=HomeNet&wifi_psk=ValidPass123&upload_url=file%3A%2F%2F%2Fetc%2Fpasswd"
    );
    let (st_bad, _) = raw_http_exchange(
        addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{bad_body}",
            bad_body.len()
        ),
    );
    assert_eq!(st_bad, 400);
    assert!(srv.try_recv_config().is_err());

    // 4. Valid POST saves config, sends on channel, and shuts server down immediately
    let ed = sample_ed25519_key(0x61, "iphone@safari");
    let ca_key = sample_ed25519_key(0x62, "ca@safari");
    let json_body = serde_json::json!({
        "token": tok,
        "developer_mode_enabled": true,
        "auto_upload_on_park": true,
        "wifi_ssid": "HomeWiFi",
        "wifi_psk": "NewStrongPass99",
        "upload_url": "http://10.0.0.50:8788/upload",
        "upload_bearer_token": "tok_safari_42",
        "ssh_authorized_keys": format!("cert-authority,principals=\"root\" {ed}\n{ed}"),
        "ssh_trusted_user_ca_keys": ca_key
    })
    .to_string();
    let (st_ok, resp_ok) = raw_http_exchange(
        addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{json_body}",
            json_body.len()
        ),
    );
    assert_eq!(st_ok, 200);
    assert!(resp_ok.contains("\"ok\":true"));

    let saved = srv.recv_config_timeout(Duration::from_secs(2)).unwrap();
    assert!(saved.developer_mode_enabled);
    assert!(saved.auto_upload_on_park);
    assert_eq!(saved.wifi_ssid.as_deref(), Some("HomeWiFi"));
    assert_eq!(saved.wifi_psk.as_deref(), Some("NewStrongPass99"));
    assert_eq!(
        saved.upload_url.as_deref(),
        Some("http://10.0.0.50:8788/upload")
    );
    assert_eq!(saved.upload_bearer_token.as_deref(), Some("tok_safari_42"));
    assert_eq!(saved.ssh_authorized_keys.len(), 2);
    assert_eq!(saved.ssh_trusted_user_ca_keys.len(), 1);
    srv.shutdown();

    // 5. require_pin=true rejects wrong PIN and accepts valid token + PIN
    let pin_srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: Duration::from_secs(30),
            initial_config: DevSyncConfig::default(),
            require_pin: true,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let p_addr = pin_srv.bind_addr();
    let p_tok = pin_srv.token().to_string();
    let p_pin = pin_srv.pin().to_string();

    let wrong_pin = serde_json::json!({ "token": p_tok, "pin": "000000" }).to_string();
    let (st_pbad, _) = raw_http_exchange(
        p_addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{wrong_pin}",
            wrong_pin.len()
        ),
    );
    if p_pin != "000000" {
        assert_eq!(st_pbad, 403);
    }
    let good_pin = serde_json::json!({
        "token": p_tok,
        "pin": p_pin,
        "developer_mode_enabled": true
    })
    .to_string();
    let (st_pok, _) = raw_http_exchange(
        p_addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{good_pin}",
            good_pin.len()
        ),
    );
    assert_eq!(st_pok, 200);
    let saved_pin = pin_srv.recv_config_timeout(Duration::from_secs(2)).unwrap();
    assert!(saved_pin.developer_mode_enabled);
    pin_srv.shutdown();

    // 6. Cooperative cancel flag aborts listener cleanly
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: Duration::from_secs(30),
            initial_config: DevSyncConfig::default(),
            require_pin: false,
            ..SetupServerConfig::default()
        },
        Some(Arc::clone(&cancel)),
    )
    .unwrap();
    cancel.store(true, Ordering::Release);
    std::thread::sleep(Duration::from_millis(150));
    assert!(cancel_srv.is_finished());
    cancel_srv.shutdown();
}

#[test]
fn setup_server_handles_safari_preconnect_fast_cancel_and_strict_http_framing() {
    let loopback_zero = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: Duration::from_secs(30),
            initial_config: DevSyncConfig::default(),
            require_pin: false,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let tok = srv.token().to_string();

    // 1. Hold an idle Safari speculative preconnect socket open (sending 0 bytes!)
    let _preconnect = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();

    // 2. Strict HTTP framing checks MUST succeed immediately despite the idle preconnect socket!
    let t0 = Instant::now();
    let (st_te, _) = raw_http_exchange(
        addr,
        "POST /save HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
    );
    assert_eq!(st_te, 501);
    assert!(t0.elapsed() < Duration::from_secs(1));

    let (st_dup_cl, _) = raw_http_exchange(
        addr,
        "POST /save HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
    );
    assert_eq!(st_dup_cl, 400);

    let (st_bad_reqline, _) = raw_http_exchange(addr, "GET / HTTP/2.0\r\nHost: localhost\r\n\r\n");
    assert_eq!(st_bad_reqline, 400);

    let (st_bad_pct_q, _) = raw_http_exchange(
        addr,
        &format!("GET /?token={tok}&x=%A HTTP/1.1\r\nHost: localhost\r\n\r\n"),
    );
    assert_eq!(st_bad_pct_q, 400);

    let bad_form = format!("token={tok}&wifi_ssid=Home%");
    let (st_bad_pct_body, _) = raw_http_exchange(
        addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{bad_form}",
            bad_form.len()
        ),
    );
    assert_eq!(st_bad_pct_body, 400);

    // 3. Real POST /save completes immediately even while the preconnect socket stays open!
    let ok_json = serde_json::json!({ "token": tok, "developer_mode_enabled": true }).to_string();
    let t_save = Instant::now();
    let (st_ok, _) = raw_http_exchange(
        addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ok_json}",
            ok_json.len()
        ),
    );
    assert_eq!(st_ok, 200);
    assert!(t_save.elapsed() < Duration::from_secs(1));
    let _saved = srv.recv_config_timeout(Duration::from_secs(2)).unwrap();

    // Shutdown MUST join rapidly (< 500 ms) even with the preconnect socket still open!
    let t_drop = Instant::now();
    srv.shutdown();
    assert!(
        t_drop.elapsed() < Duration::from_millis(500),
        "shutdown stalled on preconnect socket: {:?}",
        t_drop.elapsed()
    );

    // 4. Active Slowloris partial-header socket MUST NOT stall Reverse/unpark Drop::join()!
    let slow_srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: Duration::from_secs(30),
            initial_config: DevSyncConfig::default(),
            require_pin: false,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let mut slow_client =
        TcpStream::connect_timeout(&slow_srv.bind_addr(), Duration::from_secs(2)).unwrap();
    slow_client.write_all(b"POST /save HTTP/1.1\r\n").unwrap();
    slow_client.flush().unwrap();
    std::thread::sleep(Duration::from_millis(40));

    let t_cancel = Instant::now();
    drop(slow_srv);
    assert!(
        t_cancel.elapsed() < Duration::from_millis(500),
        "Drop::join() blocked on Slowloris client: {:?}",
        t_cancel.elapsed()
    );
}
