// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for dual-radio per-interface AP/STA controller, Linux firewall & EROFS
//! udhcpc rule builders, OpenSSH Ed25519 keygen & `SshDebugManager`, and parked iPhone QR setup server.

mod common;

use greenlight_sync::{
    CARPLAY_AP_IP, DevSyncConfig, Ed25519SigningKey, HomeWifiProfile, MockWifiPlatform,
    SetupServerConfig, SetupServerHandle, SshDebugConfig, SshDebugManager, SshError,
    StaFirewallPolicy, WifiOp, WifiStaController, base64_encode, build_sta_in_rules,
    build_sta_out_rules, detect_optional_host_certificate, detect_wlan_ifaces_at,
    format_openssh_ed25519_public, generate_openssh_ed25519_keypair, host_certificate_path,
    parse_openssh_host_cert, parse_openssh_user_cert, render_erofs_eth0_udhcpc_script,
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
    let (status, head, body) =
        common::raw_http_exchange_bytes(addr, request.as_bytes(), Duration::from_secs(3), true);
    let body_str = String::from_utf8(body).unwrap();
    (status, format!("{head}\r\n\r\n{body_str}"))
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

    // GREENLIGHT_STA_OUT: UDP 123 (NTP) and TCP 443 (HTTPS) always allowed; LAN target added strictly for validated RFC1918
    let out_https = build_sta_out_rules(None).unwrap();
    assert!(out_https.iter().any(|r| {
        r == &vec![
            "-A",
            "GREENLIGHT_STA_OUT",
            "-p",
            "udp",
            "--dport",
            "123",
            "-j",
            "ACCEPT",
        ]
    }));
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
    assert!(script.contains("ip -4 route add default via \"$r\" dev \"$interface\""));
    assert!(render_erofs_udhcpc_script("/run/mzd-init/resolv.conf;id").is_err());

    // Secondary eth0 udhcpc script uses metric 200 (never collides with Home Wi-Fi STA metric 0)
    // and preserves any existing non-empty resolv.conf owned by Home Wi-Fi STA
    let eth0_script = render_erofs_eth0_udhcpc_script("/run/mzd-init/resolv.conf").unwrap();
    assert!(eth0_script.contains("RESOLV_DST='/run/mzd-init/resolv.conf'"));
    assert!(!eth0_script.contains("/etc/resolv.conf"));
    assert!(
        eth0_script
            .contains("ip -4 route replace default via \"$r\" dev \"$interface\" metric 200")
    );
    assert!(eth0_script.contains("[ ! -s \"$RESOLV_DST\" ]"));
    assert!(render_erofs_eth0_udhcpc_script("/run/mzd-init/resolv.conf;id").is_err());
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

    // sshd_config accepts 0.0.0.0 (all interfaces) and CarPlay AP 192.168.100.1, while rejecting
    // broadcast and multicast addresses
    let all_if_conf = render_sshd_config(
        Ipv4Addr::UNSPECIFIED,
        22,
        Path::new("/run/greenlight/ssh/host"),
        Path::new("/var/lib/mzd/guest/greenlight/authorized_keys"),
        Path::new("/run/greenlight/ssh/sshd.pid"),
        Some(Path::new("/usr/bin/greenlight-sync")),
    )
    .unwrap();
    assert!(all_if_conf.contains("ListenAddress 0.0.0.0:22\n"));
    let ap_conf = render_sshd_config(
        CARPLAY_AP_IP,
        22,
        Path::new("/run/greenlight/ssh/host"),
        Path::new("/var/lib/mzd/guest/greenlight/authorized_keys"),
        Path::new("/run/greenlight/ssh/sshd.pid"),
        Some(Path::new("/usr/bin/greenlight-sync")),
    )
    .unwrap();
    assert!(ap_conf.contains("ListenAddress 192.168.100.1:22\n"));
    for forbidden in [Ipv4Addr::BROADCAST, Ipv4Addr::new(224, 0, 0, 1)] {
        assert!(
            render_sshd_config(
                forbidden,
                22,
                Path::new("/run/greenlight/ssh/host"),
                Path::new("/var/lib/mzd/guest/greenlight/authorized_keys"),
                Path::new("/run/greenlight/ssh/sshd.pid"),
                Some(Path::new("/usr/bin/greenlight-sync")),
            )
            .is_err()
        );
    }

    // Valid sshd_config with native AuthorizedKeysFile and AuthorizedKeysCommand (no TrustedUserCAKeys)
    let conf = render_sshd_config(
        Ipv4Addr::new(192, 168, 1, 42),
        22,
        Path::new("/run/greenlight/ssh/ssh_host_ed25519_key"),
        Path::new("/var/lib/mzd/guest/greenlight/authorized_keys"),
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
    assert!(conf.contains("AuthorizedKeysFile /var/lib/mzd/guest/greenlight/authorized_keys\n"));
    assert!(!conf.contains("TrustedUserCAKeys"));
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
    // Static-only SshDebugManager (allow_interactive_auth=false) fails closed with zero keys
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
        static_mgr.start("wlan1", Ipv4Addr::new(192, 168, 1, 42), &[], &mut mock_plat),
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

    // Start with plain key + cert-authority CA line -> opens TCP 2222, writes 0600 files, tears down cleanly
    let auth_key = sample_ed25519_key(0x51, "dev@mac");
    let ca_key = format!(
        "cert-authority,principals=\"root\" {}",
        sample_ed25519_key(0x52, "ca@lab")
    );
    let seed = [auth_key.clone(), ca_key];
    let prepared = mgr
        .start(
            "wlan1",
            Ipv4Addr::new(192, 168, 1, 42),
            &seed,
            &mut mock_plat,
        )
        .unwrap()
        .clone();
    assert!(mgr.is_running());
    assert!(prepared.authorized_keys_ephemeral);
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
    let rendered_auth = fs::read_to_string(&prepared.authorized_keys_path).unwrap();
    assert!(rendered_auth.contains("cert-authority,principals=\"root\" "));
    assert!(mock_plat.ops.contains(&WifiOp::SetSshInbound {
        iface: "wlan1".into(),
        port: Some(2222),
    }));

    mgr.stop(&mut mock_plat).unwrap();
    assert!(!mgr.is_running());
    assert!(!prepared.sshd_config_path.exists());
    assert!(!prepared.authorized_keys_path.exists());
    assert!(!prepared.host_key_path.exists());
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
            &mut fail_plat,
        ),
        Err(SshError::Firewall(_))
    ));
    let ops_after_fail = fail_plat.ops.len();
    rollback_mgr.stop(&mut fail_plat).unwrap();
    assert_eq!(fail_plat.ops.len(), ops_after_fail);
}

#[test]
fn ssh_debug_manager_standing_preserves_persistent_authorized_keys_and_rejects_symlinks() {
    let td = TempDir::new("ssh-stand");
    let runtime_dir = td.path().join("ssh-run");
    let fake_sshd = td.path().join("fake-sshd.sh");
    fs::write(&fake_sshd, "#!/bin/sh\ntrap 'exit 0' TERM INT\nsleep 30\n").unwrap();
    fs::set_permissions(&fake_sshd, fs::Permissions::from_mode(0o755)).unwrap();

    // Standing all-interface mode (0.0.0.0:2222) preserves BOTH persisted host key AND persisted
    // native authorized_keys (including custom principals & comments) across restarts while
    // tightening loose permissions to 0600 and scrubbing ephemeral sshd_config on stop.
    let persisted_host_key = td.path().join("persisted_host_ed25519");
    let persisted_auth_keys = td.path().join("authorized_keys");
    let custom_auth = format!(
        "# user edited\ncert-authority,principals=\"alex,root\" {}\n",
        sample_ed25519_key(0x53, "home-ca")
    );
    fs::write(&persisted_auth_keys, &custom_auth).unwrap();
    fs::set_permissions(&persisted_auth_keys, fs::Permissions::from_mode(0o644)).unwrap();

    let mut standing_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir: runtime_dir.clone(),
        host_key_path: persisted_host_key.clone(),
        authorized_keys_path: Some(persisted_auth_keys.clone()),
        sshd_bin: fake_sshd.clone(),
        auth_command_bin: PathBuf::from("/usr/bin/greenlight-sync"),
        allow_interactive_auth: true,
        port: 2222,
        ..SshDebugConfig::default()
    });
    let st_files = standing_mgr
        .start_standing(Ipv4Addr::UNSPECIFIED, &[])
        .unwrap()
        .clone();
    assert!(standing_mgr.is_running());
    assert_eq!(st_files.listen_addr, Ipv4Addr::UNSPECIFIED);
    assert!(!st_files.host_key_ephemeral);
    assert!(!st_files.authorized_keys_ephemeral);
    assert_eq!(
        fs::metadata(&persisted_auth_keys).unwrap().mode() & 0o777,
        0o600
    );
    let st_conf = fs::read_to_string(&st_files.sshd_config_path).unwrap();
    assert!(st_conf.contains("ListenAddress 0.0.0.0:2222\n"));
    assert!(st_conf.contains(&format!(
        "AuthorizedKeysFile {}\n",
        persisted_auth_keys.display()
    )));
    assert!(st_conf.contains("PasswordAuthentication no\n"));
    assert!(st_conf.contains("PermitRootLogin prohibit-password\n"));
    standing_mgr.stop_standing();
    assert!(!standing_mgr.is_running());
    assert!(!st_files.sshd_config_path.exists());
    assert!(
        persisted_host_key.is_file(),
        "persisted host key outside runtime_dir must be preserved across restarts"
    );
    assert_eq!(
        fs::read_to_string(&persisted_auth_keys).unwrap(),
        custom_auth,
        "persisted authorized_keys outside runtime_dir must be preserved verbatim across restarts"
    );

    // Symlink at persistent authorized_keys_path fails closed!
    let sym_auth = td.path().join("sym_authorized_keys");
    std::os::unix::fs::symlink(&persisted_auth_keys, &sym_auth).unwrap();
    let mut sym_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir,
        host_key_path: persisted_host_key,
        authorized_keys_path: Some(sym_auth),
        sshd_bin: fake_sshd,
        auth_command_bin: PathBuf::from("/usr/bin/greenlight-sync"),
        allow_interactive_auth: true,
        port: 2222,
        ..SshDebugConfig::default()
    });
    assert!(matches!(
        sym_mgr.start_standing(Ipv4Addr::UNSPECIFIED, &[]),
        Err(SshError::Io(_))
    ));
}

fn push_ssh_wire_str(dst: &mut Vec<u8>, data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    dst.extend_from_slice(data);
}

fn build_synthetic_ed25519_cert_line(
    subject_seed: u8,
    ca_seed: u8,
    cert_kind: u32,
    key_id: &str,
    principals: &[&str],
) -> (Vec<u8>, String) {
    let subj = Ed25519SigningKey::from_seed([subject_seed; 32]);
    let ca = Ed25519SigningKey::from_seed([ca_seed; 32]);
    let mut ca_wire = Vec::new();
    push_ssh_wire_str(&mut ca_wire, b"ssh-ed25519");
    push_ssh_wire_str(&mut ca_wire, &ca.public_key().0);

    let mut cert = Vec::new();
    push_ssh_wire_str(&mut cert, b"ssh-ed25519-cert-v01@openssh.com");
    push_ssh_wire_str(&mut cert, &[0xbb; 32]);
    push_ssh_wire_str(&mut cert, &subj.public_key().0);
    cert.extend_from_slice(&7u64.to_be_bytes());
    cert.extend_from_slice(&cert_kind.to_be_bytes());
    push_ssh_wire_str(&mut cert, key_id.as_bytes());

    let mut pbuf = Vec::new();
    for p in principals {
        push_ssh_wire_str(&mut pbuf, p.as_bytes());
    }
    push_ssh_wire_str(&mut cert, &pbuf);
    cert.extend_from_slice(&1_700_000_000u64.to_be_bytes());
    cert.extend_from_slice(&2_000_000_000u64.to_be_bytes());
    push_ssh_wire_str(&mut cert, b"");
    push_ssh_wire_str(&mut cert, b"");
    push_ssh_wire_str(&mut cert, b"");
    push_ssh_wire_str(&mut cert, &ca_wire);

    let sig = ca.sign(&cert);
    let mut sig_wire = Vec::new();
    push_ssh_wire_str(&mut sig_wire, b"ssh-ed25519");
    push_ssh_wire_str(&mut sig_wire, &sig.0);
    push_ssh_wire_str(&mut cert, &sig_wire);

    let line = format!(
        "ssh-ed25519-cert-v01@openssh.com {} {key_id}\n",
        base64_encode(&cert)
    );
    (cert, line)
}

#[test]
fn ssh_debug_manager_optional_host_certificate_validation_and_live_usb_isolation() {
    let td = TempDir::new("host-cert");
    let runtime_dir = td.path().join("ssh-run");
    let state_dir = td.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let fake_sshd = td.path().join("fake-sshd.sh");
    fs::write(&fake_sshd, "#!/bin/sh\ntrap 'exit 0' TERM INT\nsleep 30\n").unwrap();
    fs::set_permissions(&fake_sshd, fs::Permissions::from_mode(0o755)).unwrap();

    // 1. parse_openssh_host_cert accepts IPv4, wildcard DNS, and IPv6 host principals (kind==2)
    //    while rejecting user certs (kind==1), and parse_openssh_user_cert still rejects kind==2.
    let (host_blob, host_cert_line) = build_synthetic_ed25519_cert_line(
        0x71,
        0x72,
        2,
        "bench-cmu.example",
        &["192.0.2.10", "*.car.example", "2001:db8::1"],
    );
    let parsed_host =
        parse_openssh_host_cert("ssh-ed25519-cert-v01@openssh.com", &host_blob).unwrap();
    assert_eq!(
        parsed_host.valid_principals,
        vec!["192.0.2.10", "*.car.example", "2001:db8::1"]
    );
    assert!(parse_openssh_user_cert("ssh-ed25519-cert-v01@openssh.com", &host_blob).is_err());

    let (user_blob, user_cert_line) =
        build_synthetic_ed25519_cert_line(0x73, 0x72, 1, "dev-user", &["root"]);
    assert!(parse_openssh_host_cert("ssh-ed25519-cert-v01@openssh.com", &user_blob).is_err());

    // 2. Installed standing sshd emits HostCertificate right after HostKey when valid non-symlink
    //    `<host_key_path>-cert.pub` exists, and preserves it untouched across stop_standing().
    let persisted_host_key = state_dir.join("ssh_host_ed25519_key");
    let cert_path = host_certificate_path(&persisted_host_key);
    assert_eq!(cert_path, state_dir.join("ssh_host_ed25519_key-cert.pub"));
    assert_eq!(detect_optional_host_certificate(&persisted_host_key), None);

    fs::write(&cert_path, &host_cert_line).unwrap();
    fs::set_permissions(&cert_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        detect_optional_host_certificate(&persisted_host_key),
        Some(cert_path.clone())
    );

    let mut installed_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir: runtime_dir.clone(),
        host_key_path: persisted_host_key.clone(),
        authorized_keys_path: Some(state_dir.join("authorized_keys")),
        sshd_bin: fake_sshd.clone(),
        auth_command_bin: PathBuf::from("/usr/bin/greenlight-sync"),
        allow_interactive_auth: true,
        port: 2222,
        ..SshDebugConfig::default()
    });
    let files = installed_mgr
        .start_standing(Ipv4Addr::UNSPECIFIED, &[])
        .unwrap()
        .clone();
    assert_eq!(files.host_cert_path, Some(cert_path.clone()));
    let conf = fs::read_to_string(&files.sshd_config_path).unwrap();
    assert!(conf.contains(&format!(
        "HostKey {}\nHostCertificate {}\n",
        persisted_host_key.display(),
        cert_path.display()
    )));
    installed_mgr.stop_standing();
    assert_eq!(fs::read_to_string(&cert_path).unwrap(), host_cert_line);

    // 3. Invalid host cert files (group/world writable, user cert, garbage, symlink) are ignored
    //    fail-closed without breaking sshd startup.
    fs::set_permissions(&cert_path, fs::Permissions::from_mode(0o664)).unwrap();
    assert_eq!(detect_optional_host_certificate(&persisted_host_key), None);

    fs::write(&cert_path, &user_cert_line).unwrap();
    fs::set_permissions(&cert_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(detect_optional_host_certificate(&persisted_host_key), None);

    fs::write(&cert_path, "not-a-valid-cert\n").unwrap();
    assert_eq!(detect_optional_host_certificate(&persisted_host_key), None);

    let real_other = td.path().join("other-host-cert.pub");
    fs::write(&real_other, &host_cert_line).unwrap();
    fs::set_permissions(&real_other, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(&cert_path).unwrap();
    std::os::unix::fs::symlink(&real_other, &cert_path).unwrap();
    assert_eq!(detect_optional_host_certificate(&persisted_host_key), None);
    let fallback_files = installed_mgr
        .start_standing(Ipv4Addr::UNSPECIFIED, &[])
        .unwrap()
        .clone();
    assert_eq!(fallback_files.host_cert_path, None);
    assert!(
        !fs::read_to_string(&fallback_files.sshd_config_path)
            .unwrap()
            .contains("HostCertificate")
    );
    installed_mgr.stop_standing();

    // 4. Live-USB Try (`host_key_path` inside `runtime_dir`) NEVER reads or emits HostCertificate!
    fs::create_dir_all(&runtime_dir).unwrap();
    let eph_host_key = runtime_dir.join("ssh_host_ed25519_key");
    let eph_cert = host_certificate_path(&eph_host_key);
    fs::write(&eph_cert, &host_cert_line).unwrap();
    fs::set_permissions(&eph_cert, fs::Permissions::from_mode(0o600)).unwrap();
    let mut eph_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir,
        host_key_path: eph_host_key,
        authorized_keys_path: None,
        sshd_bin: fake_sshd,
        auth_command_bin: PathBuf::from("/usr/bin/greenlight-sync"),
        allow_interactive_auth: true,
        port: 2222,
        ..SshDebugConfig::default()
    });
    let eph_files = eph_mgr
        .start_standing(Ipv4Addr::UNSPECIFIED, &[])
        .unwrap()
        .clone();
    assert!(eph_files.host_key_ephemeral);
    assert_eq!(eph_files.host_cert_path, None);
    assert!(
        !fs::read_to_string(&eph_files.sshd_config_path)
            .unwrap()
            .contains("HostCertificate")
    );
    eph_mgr.stop_standing();
}

#[test]
fn setup_server_direct_http_same_origin_json_validation_and_immediate_shutdown() {
    let loopback_zero = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let mut initial = DevSyncConfig::default();
    initial.developer_mode_enabled = true;
    initial.auto_upload_on_park = false;
    initial.wifi_ssid = Some("OldNet".to_string());
    initial.wifi_psk = Some("OldSecretPass123".to_string());

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: None,
            initial_config: initial,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    assert_eq!(srv.setup_url(), format!("HTTP://{addr}"));

    // 1. Direct GET / works immediately with 200 OK (zero tokens, zero cookies) and never leaks PSK
    let (st_get, body_get) =
        raw_http_exchange(addr, &format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n"));
    assert_eq!(st_get, 200);
    assert!(body_get.contains("<h1 class=\"brand-title\">Greenlight</h1>"));
    assert!(!body_get.contains("OldSecretPass123"));

    // 2. Non-JSON Content-Type on POST /save rejected fail-closed with 415
    let form_body = "wifi_ssid=HomeNet&wifi_psk=ValidPass123";
    let (st_form, _) = raw_http_exchange(
        addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form_body}",
            form_body.len()
        ),
    );
    assert_eq!(st_form, 415);

    // 3. Invalid JSON POST /save rejected with 400 (keeps server alive)
    let bad_json = serde_json::json!({
        "wifi_ssid": "HomeNet",
        "wifi_psk": "ValidPass123",
        "upload_url": "file:///etc/passwd"
    })
    .to_string();
    let (st_bad, _) = raw_http_exchange(
        addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{bad_json}",
            bad_json.len()
        ),
    );
    assert_eq!(st_bad, 400);
    assert!(srv.try_recv_config().is_err());

    // 4. Valid JSON POST /save saves config, sends on channel, and shuts server down immediately
    let json_body = serde_json::json!({
        "developer_mode_enabled": true,
        "auto_upload_on_park": true,
        "wifi_ssid": "HomeWiFi",
        "wifi_psk": "NewStrongPass99",
        "upload_url": "http://10.0.0.50:8788/upload",
        "upload_bearer_token": "tok_safari_42"
    })
    .to_string();
    let (st_ok, resp_ok) = raw_http_exchange(
        addr,
        &format!(
            "POST /save HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{json_body}",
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
    srv.shutdown();

    // 5. Optional timeout shuts server down cleanly when configured; None stays open until cancelled
    let timed_srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: Some(Duration::from_millis(80)),
            initial_config: DevSyncConfig::default(),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(timed_srv.is_finished());
    timed_srv.shutdown();

    // 6. Cooperative cancel flag aborts listener cleanly (with default timeout: None)
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: None,
            initial_config: DevSyncConfig::default(),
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
            timeout: None,
            initial_config: DevSyncConfig::default(),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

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

    let (st_dup_host, _) = raw_http_exchange(
        addr,
        "GET / HTTP/1.1\r\nHost: localhost\r\nHost: evil.com\r\n\r\n",
    );
    assert_eq!(st_dup_host, 400);

    let (st_bad_ver, _) = raw_http_exchange(addr, "GET / HTTP/2.0\r\nHost: localhost\r\n\r\n");
    assert_eq!(st_bad_ver, 400);

    let (st_bad_reqline, _) = raw_http_exchange(addr, "GET / BADPROTO\r\nHost: localhost\r\n\r\n");
    assert_eq!(st_bad_reqline, 400);

    let (st_bad_hdr, _) =
        raw_http_exchange(addr, "GET / HTTP/1.1\r\nMalformedHeaderNoColon\r\n\r\n");
    assert_eq!(st_bad_hdr, 400);

    // 3. Real POST /save completes immediately even while the preconnect socket stays open!
    let ok_json = serde_json::json!({ "developer_mode_enabled": true }).to_string();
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
            timeout: None,
            initial_config: DevSyncConfig::default(),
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

#[test]
fn setup_server_rejects_chunked_smuggled_second_request_without_executing_it() {
    let loopback_zero = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: loopback_zero,
            timeout: None,
            initial_config: DevSyncConfig::default(),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    let smuggled_body = "{\"developer_mode_enabled\":true}";
    let raw = format!(
        "POST /save HTTP/1.1\r\nHost: {addr}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n\
         POST /save HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{smuggled_body}",
        smuggled_body.len()
    );

    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    s.write_all(raw.as_bytes()).unwrap();
    s.flush().unwrap();

    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    let resp_str = String::from_utf8_lossy(&resp);
    assert!(
        resp_str.starts_with("HTTP/1.1 501"),
        "expected 501 Not Implemented for chunked request, got {resp_str:?}"
    );
    assert!(
        resp_str.to_ascii_lowercase().contains("connection: close"),
        "expected Connection: close on 501 rejection, got {resp_str:?}"
    );
    assert!(
        !resp_str.contains("200 OK"),
        "smuggled second request must never produce a 200 OK response: {resp_str:?}"
    );

    std::thread::sleep(Duration::from_millis(40));
    assert!(
        srv.try_recv_config().is_err(),
        "smuggled POST /save after rejected Transfer-Encoding: chunked must never execute"
    );

    let t_shut = Instant::now();
    srv.shutdown();
    assert!(t_shut.elapsed() < Duration::from_millis(500));
}
