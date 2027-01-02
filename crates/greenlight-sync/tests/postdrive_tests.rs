// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit & integration tests for `greenlight-sync` crypto (SHA-256/512, Ed25519) and
//! WL1285Q Wi-Fi STA firewall, PSK zeroize hygiene, and IPv4-only enforcement.

use greenlight_sync::{
    CryptoError, DEFAULT_WPA_CONF_PATH, Ed25519PublicKey, Ed25519Signature, Ed25519SigningKey,
    HomeWifiProfile, MockWifiPlatform, Sha256, Sha512, StaLease, WifiError, WifiOp, WifiPlatform,
    WifiStaController, enforce_iface_ipv4_only_at, ensure_secure_dir, remove_wpa_config_secure,
    write_wpa_config_secure,
};
use std::fs;
use std::io::Cursor;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static TEST_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "greenlight-sync-test-{tag}-{}-{id}",
            std::process::id()
        ));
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

// ── 1. FIPS 180-4 SHA-256/SHA-512 & RFC 8032 Ed25519 (+ P0-1 Small-Order Guard) ──

#[test]
fn sha256_and_sha512_match_nist_vectors_and_streaming_reader() {
    assert_eq!(
        Sha256::hash_bytes(b"abc").to_hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let sha512_abc = greenlight_sync::crypto::encode_hex(&Sha512::hash_bytes(b"abc"));
    assert_eq!(
        sha512_abc,
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );

    // Multi-chunk (> 64 KiB) streaming hash_reader matches hash_bytes
    let payload: Vec<u8> = (0..150_000u32)
        .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
        .collect();
    let expected = Sha256::hash_bytes(&payload);
    let mut cursor = Cursor::new(&payload);
    let (streamed, n) = Sha256::hash_reader(&mut cursor).unwrap();
    assert_eq!(n, payload.len() as u64);
    assert_eq!(streamed, expected);
}

#[test]
fn ed25519_matches_official_rfc8032_section_7_1_vectors_and_rejects_forgeries() {
    // RFC 8032 §7.1 TEST 1 (empty message)
    let sk1 = Ed25519SigningKey::from_seed_hex(
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    )
    .unwrap();
    assert_eq!(
        sk1.public_key().to_hex(),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    );
    // P1-5: Debug redacts secret seed
    let dbg = format!("{sk1:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("9d61b19deffd"));

    let sig1 = sk1.sign(b"");
    assert_eq!(
        sig1.to_hex(),
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    );
    assert!(sk1.public_key().verify(b"", &sig1).is_ok());

    // RFC 8032 §7.1 TEST 2 (1-byte message 0x72)
    let sk2 = Ed25519SigningKey::from_seed_hex(
        "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
    )
    .unwrap();
    assert_eq!(
        sk2.public_key().to_hex(),
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
    );
    let sig2 = sk2.sign(&[0x72]);
    assert_eq!(
        sig2.to_hex(),
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
    );
    assert!(sk2.public_key().verify(&[0x72], &sig2).is_ok());

    // RFC 8032 §7.1 TEST 3 (2-byte message 0xaf82)
    let sk3 = Ed25519SigningKey::from_seed_hex(
        "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
    )
    .unwrap();
    assert_eq!(
        sk3.public_key().to_hex(),
        "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025"
    );
    let sig3 = sk3.sign(&[0xaf, 0x82]);
    assert_eq!(
        sig3.to_hex(),
        "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a"
    );
    assert!(sk3.public_key().verify(&[0xaf, 0x82], &sig3).is_ok());

    // Reject flipped message bit
    assert_eq!(
        sk3.public_key().verify(&[0xaf, 0x83], &sig3),
        Err(CryptoError::SignatureMismatch)
    );

    // Reject wrong public key
    assert_eq!(
        sk1.public_key().verify(&[0xaf, 0x82], &sig3),
        Err(CryptoError::SignatureMismatch)
    );

    // Reject non-canonical S >= L
    let mut bad_s = sig1.0;
    bad_s[32..64].fill(0xff);
    assert_eq!(
        sk1.public_key().verify(b"", &Ed25519Signature(bad_s)),
        Err(CryptoError::NonCanonicalScalar)
    );

    // Reject non-canonical public key y >= 2^255 - 19
    let mut bad_pk = [0xffu8; 32];
    bad_pk[31] = 0x7f; // 2^255 - 1 >= p
    assert_eq!(
        Ed25519PublicKey(bad_pk).verify(b"", &sig1),
        Err(CryptoError::InvalidPublicKey)
    );
}

#[test]
fn ed25519_p0_1_rejects_small_order_public_keys_and_r_points() {
    let valid_sk = Ed25519SigningKey::from_seed([0x11u8; 32]);
    let valid_pk = valid_sk.public_key();
    let valid_sig = valid_sk.sign(b"greenlight-ota-v1\n{}");

    // 1. Identity point (order 1): 0100..00
    let mut identity = [0u8; 32];
    identity[0] = 0x01;
    // Universal forgery attempt (R = identity, S = 0) against identity key MUST be rejected!
    let mut forged_id_sig = [0u8; 64];
    forged_id_sig[..32].copy_from_slice(&identity);
    assert_eq!(
        Ed25519PublicKey(identity)
            .verify(b"arbitrary forged OTA", &Ed25519Signature(forged_id_sig)),
        Err(CryptoError::InvalidPublicKey)
    );
    assert_eq!(
        Ed25519PublicKey(identity).verify(b"msg", &valid_sig),
        Err(CryptoError::InvalidPublicKey)
    );

    // 2. All-zero point (order 4: (sqrt(-1), 0)): 00..00
    let zero_pk = [0u8; 32];
    assert_eq!(
        Ed25519PublicKey(zero_pk).verify(b"arbitrary forged OTA", &valid_sig),
        Err(CryptoError::InvalidPublicKey)
    );
    let mut zero_r_sig = [0u8; 64];
    zero_r_sig[..32].copy_from_slice(&zero_pk);
    assert_eq!(
        Ed25519PublicKey(zero_pk).verify(b"arbitrary forged OTA", &Ed25519Signature(zero_r_sig)),
        Err(CryptoError::InvalidPublicKey)
    );

    // 3. Order-2 point (0, -1 mod p): ecff..ff7f
    let mut order2 = [0xffu8; 32];
    order2[0] = 0xec;
    order2[31] = 0x7f;
    assert_eq!(
        Ed25519PublicKey(order2).verify(b"arbitrary forged OTA", &valid_sig),
        Err(CryptoError::InvalidPublicKey)
    );

    // 4. Small-order R paired with a valid prime-order public key MUST be rejected!
    for small_r in [identity, zero_pk, order2] {
        let mut bad_r = valid_sig.0;
        bad_r[..32].copy_from_slice(&small_r);
        assert_eq!(
            valid_pk.verify(b"greenlight-ota-v1\n{}", &Ed25519Signature(bad_r)),
            Err(CryptoError::InvalidSignatureEncoding)
        );
    }
}

// ── 4. WL1285Q Sequential AP -> STA Wi-Fi, Firewall & PSK Hygiene (P0-2/P0-3/P1-2) ──

fn sample_wifi_profile() -> HomeWifiProfile {
    HomeWifiProfile {
        ssid: "GarageNet-24G".into(),
        psk: "super-secret-passphrase".into(),
        iface: "wlan0".into(),
        country_code: "US".into(),
        assoc_timeout_ms: 8_000,
        dhcp_timeout_ms: 6_000,
        ca_bundle_path: PathBuf::from("/etc/ssl/certs/ca-certificates.crt"),
    }
}

#[test]
fn wifi_sta_enforces_exact_firewall_before_link_up_and_cleans_up_psk() {
    assert_eq!(DEFAULT_WPA_CONF_PATH, "/run/greenlight/sta-wpa.conf");

    let profile = sample_wifi_profile();
    // P0-2: Debug MUST redact PSK!
    let dbg = format!("{profile:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("super-secret-passphrase"));

    let conf = profile.render_wpa_supplicant_conf().unwrap();
    assert!(conf.contains("key_mgmt=WPA-PSK"));
    assert!(conf.contains("proto=RSN"));
    assert!(conf.contains("pairwise=CCMP"));
    // P2-5: Unused ctrl_interface omitted
    assert!(!conf.contains("ctrl_interface"));

    let mut ctrl = WifiStaController::new(MockWifiPlatform::default());
    let lease = ctrl.connect_sta(&profile).unwrap();
    assert_eq!(lease.ipv4_addr, "192.168.1.42");
    assert!(ctrl.is_sta_active());

    ctrl.teardown_for_sleep().unwrap();
    assert!(!ctrl.is_sta_active());

    let ops = &ctrl.platform().ops;
    assert_eq!(ops[0], WifiOp::StopApServices("wlan0".into()));
    assert_eq!(ops[1], WifiOp::SwitchToManaged("wlan0".into()));
    // P0-3: Firewall + IPv6 disable MUST run strictly BEFORE LinkUp, WriteWpaConfig, or StartWpaSupplicant!
    assert_eq!(ops[2], WifiOp::ApplyFirewallAndDropIpv6Ra("wlan0".into()));
    assert_eq!(ops[3], WifiOp::LinkUp("wlan0".into()));
    assert!(matches!(ops[4], WifiOp::WriteWpaConfig { .. }));
    assert!(matches!(ops[5], WifiOp::StartWpaSupplicant { .. }));
    assert_eq!(ops[6], WifiOp::WaitAssociated("wlan0".into()));
    assert_eq!(ops[7], WifiOp::AcquireDhcpV4("wlan0".into()));
    // Teardown symmetry: LinkDown runs strictly BEFORE ClearFirewall!
    assert_eq!(ops[8], WifiOp::StopStaServices("wlan0".into()));
    assert!(matches!(ops[9], WifiOp::RemoveWpaConfig(_)));
    assert_eq!(ops[10], WifiOp::LinkDown("wlan0".into()));
    assert_eq!(ops[11], WifiOp::ClearFirewall("wlan0".into()));
}

#[test]
fn wifi_sta_fails_closed_cleans_partial_firewall_restores_ap_and_validates_inputs() {
    let profile = sample_wifi_profile();

    // P0-3: Firewall failure -> MUST NOT bring link UP, write wpa.conf, or start wpa_supplicant,
    // AND MUST still run ClearFirewall to scrub any partially installed iptables rules!
    let mut ctrl = WifiStaController::new(MockWifiPlatform {
        fail_firewall: Some("iptables missing".into()),
        ..MockWifiPlatform::default()
    });
    assert!(matches!(
        ctrl.connect_sta(&profile),
        Err(WifiError::FirewallFailed(_))
    ));
    let ops = &ctrl.platform().ops;
    assert!(!ops.iter().any(|op| matches!(
        op,
        WifiOp::LinkUp(_) | WifiOp::StartWpaSupplicant { .. } | WifiOp::WriteWpaConfig { .. }
    )));
    assert!(
        ops.iter().any(|op| matches!(op, WifiOp::ClearFirewall(_))),
        "partial firewall failure must still run ClearFirewall cleanup"
    );

    // P1-2: teardown_and_restore_ap MUST still invoke restore_ap_mode even if teardown failed!
    let mut ctrl_restore = WifiStaController::new(MockWifiPlatform {
        fail_teardown: Some("pid gone".into()),
        ..MockWifiPlatform::default()
    });
    ctrl_restore.connect_sta(&profile).unwrap();
    let res = ctrl_restore.teardown_and_restore_ap();
    assert!(matches!(res, Err(WifiError::TeardownFailed(_))));
    assert!(
        ctrl_restore
            .platform()
            .ops
            .iter()
            .any(|op| matches!(op, WifiOp::RestoreApMode(_))),
        "restore_ap_mode must still execute when teardown errors"
    );

    // P1-2: restore_ap_mode errors (e.g. `iw` failure) are propagated
    let mut ctrl_iw_err = WifiStaController::new(MockWifiPlatform {
        fail_restore_ap: Some("iw failed".into()),
        ..MockWifiPlatform::default()
    });
    ctrl_iw_err.connect_sta(&profile).unwrap();
    assert!(matches!(
        ctrl_iw_err.teardown_and_restore_ap(),
        Err(WifiError::RestoreApFailed(_))
    ));

    // P0-3: Leading `-` or digit in iface rejected (blocks CLI flag injection)
    let mut bad_dash_iface = profile.clone();
    bad_dash_iface.iface = "-iwlan0".into();
    assert!(matches!(
        bad_dash_iface.validate(),
        Err(WifiError::InvalidConfig(_))
    ));
    let mut bad_digit_iface = profile.clone();
    bad_digit_iface.iface = "0wlan0".into();
    assert!(matches!(
        bad_digit_iface.validate(),
        Err(WifiError::InvalidConfig(_))
    ));

    // Config injection & P2-4 non-ASCII PSK rejection
    let mut bad_ssid = profile.clone();
    bad_ssid.ssid = "Home\"\npriority=99".into();
    assert!(matches!(
        bad_ssid.validate(),
        Err(WifiError::InvalidConfig(_))
    ));

    let mut non_ascii_psk = profile.clone();
    non_ascii_psk.psk = "passphrase-é-utf8".into();
    assert!(matches!(
        non_ascii_psk.validate(),
        Err(WifiError::InvalidConfig(_))
    ));

    let mut short_psk = profile;
    short_psk.psk = "1234567".into();
    assert!(matches!(
        short_psk.validate(),
        Err(WifiError::InvalidConfig(_))
    ));
}

struct SharedMockWifi {
    ops: Arc<Mutex<Vec<WifiOp>>>,
}

impl WifiPlatform for SharedMockWifi {
    fn stop_ap_services(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::StopApServices(iface.into()));
        Ok(())
    }
    fn switch_to_managed_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::SwitchToManaged(iface.into()));
        Ok(())
    }
    fn apply_sta_firewall_and_drop_ipv6_ra(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::ApplyFirewallAndDropIpv6Ra(iface.into()));
        Ok(())
    }
    fn link_up(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops.lock().unwrap().push(WifiOp::LinkUp(iface.into()));
        Ok(())
    }
    fn write_wpa_config(&mut self, path: &Path, content: &str) -> Result<(), WifiError> {
        self.ops.lock().unwrap().push(WifiOp::WriteWpaConfig {
            path: path.to_path_buf(),
            content: content.into(),
        });
        Ok(())
    }
    fn start_wpa_supplicant(&mut self, iface: &str, conf_path: &Path) -> Result<(), WifiError> {
        self.ops.lock().unwrap().push(WifiOp::StartWpaSupplicant {
            iface: iface.into(),
            conf_path: conf_path.to_path_buf(),
        });
        Ok(())
    }
    fn wait_sta_associated(&mut self, iface: &str, _: Duration) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::WaitAssociated(iface.into()));
        Ok(())
    }
    fn acquire_dhcp_v4(&mut self, iface: &str, _: Duration) -> Result<StaLease, WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::AcquireDhcpV4(iface.into()));
        Ok(StaLease {
            iface: iface.into(),
            ipv4_addr: "192.168.1.99".into(),
            gateway: None,
        })
    }
    fn stop_sta_services(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::StopStaServices(iface.into()));
        Ok(())
    }
    fn remove_wpa_config(&mut self, path: &Path) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::RemoveWpaConfig(path.to_path_buf()));
        Ok(())
    }
    fn clear_sta_firewall(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::ClearFirewall(iface.into()));
        Ok(())
    }
    fn link_down(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::LinkDown(iface.into()));
        Ok(())
    }
    fn restore_ap_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .lock()
            .unwrap()
            .push(WifiOp::RestoreApMode(iface.into()));
        Ok(())
    }
}

#[test]
fn wifi_p0_2_secure_wpa_file_zeroize_symlink_defense_and_controller_drop() {
    let tmp = TempDir::new("wpa-sec");
    let run_dir = tmp.path().join("greenlight-run");
    let conf_path = run_dir.join("sta-wpa.conf");
    let secret = "network={\n    psk=\"ultra-secret-key-999\"\n}\n";

    // 1. Pre-create a world-readable 0644 file -> write_wpa_config_secure replaces with 0700 dir + 0600 file!
    fs::create_dir_all(&run_dir).unwrap();
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&conf_path, "stale-old-data").unwrap();
    fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o644)).unwrap();

    write_wpa_config_secure(&conf_path, secret).unwrap();
    assert_eq!(fs::metadata(&run_dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&conf_path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::read_to_string(&conf_path).unwrap(), secret);

    // 2. Verify remove_wpa_config_secure overwrites disk inode with ALL ZEROS before unlinking!
    // Creating a second hardlink to the same inode lets us inspect the exact bytes scrubbed prior to unlink.
    let probe_link = run_dir.join("inode-probe");
    fs::hard_link(&conf_path, &probe_link).unwrap();
    remove_wpa_config_secure(&conf_path).unwrap();
    assert!(!conf_path.exists());
    let scrubbed = fs::read(&probe_link).unwrap();
    assert_eq!(scrubbed.len(), secret.len());
    assert!(
        scrubbed.iter().all(|&b| b == 0),
        "remove_wpa_config_secure MUST overwrite all bytes with zeros before unlink"
    );

    // 3. Symlink at conf_path -> target MUST NOT be overwritten!
    let victim = tmp.path().join("victim.txt");
    fs::write(&victim, "DO_NOT_OVERWRITE").unwrap();
    symlink(&victim, &conf_path).unwrap();
    write_wpa_config_secure(&conf_path, secret).unwrap();
    assert_eq!(fs::read_to_string(&victim).unwrap(), "DO_NOT_OVERWRITE");
    assert!(
        !fs::symlink_metadata(&conf_path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    remove_wpa_config_secure(&conf_path).unwrap();

    // 4. Symlink directory -> ensure_secure_dir MUST fail closed!
    let real_other = tmp.path().join("real-other");
    fs::create_dir_all(&real_other).unwrap();
    let sym_dir = tmp.path().join("sym-dir");
    symlink(&real_other, &sym_dir).unwrap();
    assert!(ensure_secure_dir(&sym_dir).is_err());

    // 5. WifiStaController::drop MUST automatically clean up on early drop without teardown!
    let ops_log = Arc::new(Mutex::new(Vec::new()));
    {
        let mut ctrl = WifiStaController::new(SharedMockWifi {
            ops: Arc::clone(&ops_log),
        });
        ctrl.connect_sta(&sample_wifi_profile()).unwrap();
        // Intentionally drop `ctrl` WITHOUT calling teardown_for_sleep()!
    }
    let ops = ops_log.lock().unwrap();
    assert!(ops.contains(&WifiOp::StopStaServices("wlan0".into())));
    assert!(
        ops.iter()
            .any(|op| matches!(op, WifiOp::RemoveWpaConfig(_)))
    );
    assert!(ops.contains(&WifiOp::LinkDown("wlan0".into())));
    assert!(ops.contains(&WifiOp::ClearFirewall("wlan0".into())));
}

#[test]
fn enforce_iface_ipv4_only_at_writes_one_rejects_symlink_and_handles_missing() {
    let tmp = TempDir::new("ipv4-only");
    fs::create_dir_all(tmp.path()).unwrap();

    // 1. Regular sysctl file: overwrites "0\n" (and longer content) cleanly with "1\n".
    let sysctl_path = tmp.path().join("disable_ipv6");
    fs::write(&sysctl_path, "0\n").unwrap();
    enforce_iface_ipv4_only_at(&sysctl_path).unwrap();
    assert_eq!(fs::read_to_string(&sysctl_path).unwrap(), "1\n");

    fs::write(&sysctl_path, "0000\n").unwrap();
    enforce_iface_ipv4_only_at(&sysctl_path).unwrap();
    assert_eq!(fs::read_to_string(&sysctl_path).unwrap(), "1\n");

    // 2. Symlink at sysctl path: fails closed without modifying the target file.
    let target = tmp.path().join("victim_disable_ipv6");
    fs::write(&target, "0\n").unwrap();
    let sym = tmp.path().join("sym_disable_ipv6");
    symlink(&target, &sym).unwrap();
    assert!(enforce_iface_ipv4_only_at(&sym).is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "0\n");

    // 3. Directory path: fails closed.
    let sub_dir = tmp.path().join("dir_not_file");
    fs::create_dir_all(&sub_dir).unwrap();
    assert!(enforce_iface_ipv4_only_at(&sub_dir).is_err());

    // 4. Missing path (e.g., kernel without IPv6 sysctl): succeeds cleanly without creating it.
    let missing = tmp.path().join("no_such_disable_ipv6");
    enforce_iface_ipv4_only_at(&missing).unwrap();
    assert!(!missing.exists());
}

#[test]
fn wpa_config_secure_write_fsync_and_zeroize_remove_roundtrip() {
    let tmp = TempDir::new("wpa-strict-sync");
    let conf_dir = tmp.path().join("run-dir");
    let conf_path = conf_dir.join("sta-wpa.conf");

    write_wpa_config_secure(&conf_path, "network={\n  ssid=\"HomeNet\"\n}\n")
        .expect("write + strict fsync wpa config");
    assert_eq!(fs::metadata(&conf_dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&conf_path).unwrap().mode() & 0o777, 0o600);

    remove_wpa_config_secure(&conf_path).expect("zeroize + strict fsync + unlink wpa config");
    assert!(!conf_path.exists());
    // Idempotent when already removed.
    remove_wpa_config_secure(&conf_path).expect("idempotent remove on missing wpa config");
}
