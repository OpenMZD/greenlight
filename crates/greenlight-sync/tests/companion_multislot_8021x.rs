// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for Zero-USB Kodo Companion upgrades:
//! - HomeLink-style multi-slot Wi-Fi (5 slots), backward-compatible legacy deserialization,
//!   UTF-8 emoji hex SSID rendering, `AutoOnPark` vs `OnDemandOnly` filtering
//! - 802.1X EAP-TLS (.p12 & .pem) + EAP-PEAP `wpa_supplicant.conf`, `<= 64 KiB` cert storage/cleanup
//! - Unified S3-compatible public-PUT uploader (`PUT <base>/<device_id>/<ts>-<ver>.tar.gz`),
//!   on-car privacy scrubber (GPS, names, SSIDs, salted MAC hash), and `<= 2 KiB` `summary.json`
//! - Quiet Kodo Obsidian Mobile Companion Server (port-80 29-char Alphanumeric QR URL,
//!   `GET /<TOKEN>` -> `HttpOnly; SameSite=Strict` cookie -> `302 /`, CSRF-guarded JSON/multipart
//!   API, live RAM log download, `iw` scan unescaping, and 10-attempt lockout)

use flate2::read::GzDecoder;
use greenlight_sync::{
    CARPLAY_AP_IP, CompanionEvent, CompanionStatusSnapshot, DEFAULT_SETUP_SERVER_PORT,
    DEFAULT_TELEMETRY_UPLOAD_URL, DevSyncConfig, HomeWifiProfile, HttpLogUploader,
    HttpUploadConfig, LogBundleSources, LogUploader, MAX_FAILED_TOKEN_ATTEMPTS,
    MAX_SUMMARY_JSON_BYTES, MAX_WIFI_CERT_BYTES, MockWifiPlatform, PrivacyScrubConfig,
    SHORT_TOKEN_LEN, SavedWifiNetwork, SetupServerConfig, SetupServerHandle, StaFirewallPolicy,
    UploadMethod, UploadUrlPolicy, WifiAuth, WifiCertKind, WifiConnectMode, WifiStaController,
    base64_encode, build_ram_log_bundle, build_s3_object_url, default_setup_bind_addr,
    format_s3_bundle_filename, hash_mac_address, parse_iw_scan_ssids, scrub_public_log_bytes,
    store_wifi_cert, validate_uuid_v4, wifi_certs_dir,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

static COMP_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COMP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gl-sync-comp-{tag}-{}-{id}", std::process::id()));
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

const SAMPLE_CA_PEM: &[u8] =
    b"-----BEGIN CERTIFICATE-----\nMIIBTESTCA==\n-----END CERTIFICATE-----\n";
const SAMPLE_CLIENT_PEM: &[u8] =
    b"-----BEGIN CERTIFICATE-----\nMIIBTESTCLIENT==\n-----END CERTIFICATE-----\n";
const SAMPLE_KEY_PEM: &[u8] =
    b"-----BEGIN PRIVATE KEY-----\nMIIEVQIBADANBg==\n-----END PRIVATE KEY-----\n";

fn sample_der_p12() -> Vec<u8> {
    // Valid DER SEQUENCE envelope: 0x30 0x12 <18 bytes>
    let mut b = vec![0x30, 0x12];
    b.extend_from_slice(&[0x02, 0x01, 0x03, 0x30, 0x0d]);
    b.extend_from_slice(&[0xaa; 13]);
    b
}

fn raw_http_bytes(addr: SocketAddr, req: &[u8]) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(req).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..sep]).to_string();
    let body = raw[sep + 4..].to_vec();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head, body)
}

fn extract_tar_gz(gz: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut dec = GzDecoder::new(gz);
    let mut tar = Vec::new();
    dec.read_to_end(&mut tar).unwrap();
    let mut out = BTreeMap::new();
    let mut off = 0usize;
    while off + 512 <= tar.len() {
        let hdr = &tar[off..off + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = String::from_utf8(hdr[..name_end].to_vec()).unwrap();
        let sz_end = hdr[124..136]
            .iter()
            .position(|&b| b == 0 || b == b' ')
            .unwrap_or(12);
        let sz_str = std::str::from_utf8(&hdr[124..124 + sz_end]).unwrap();
        let sz = usize::from_str_radix(sz_str, 8).unwrap();
        let data_start = off + 512;
        out.insert(name, tar[data_start..data_start + sz].to_vec());
        off = data_start + sz.div_ceil(512) * 512;
    }
    out
}

#[test]
fn multislot_wifi_supports_utf8_emoji_hex_ssids_legacy_compat_and_connect_mode_filtering() {
    // 1. Legacy single-slot JSON deserializes backward-compatibly with sane defaults
    let legacy_json = r#"{
        "developer_mode_enabled": true,
        "auto_upload_on_park": true,
        "wifi_ssid": "LegacyHome",
        "wifi_psk": "LegacyPassphrase123"
    }"#;
    let legacy: DevSyncConfig = serde_json::from_str(legacy_json).unwrap();
    legacy.validate().unwrap();
    assert!(legacy.auto_download_updates);
    assert!(legacy.share_diagnostics);
    assert!(legacy.scrub_public_uploads());
    assert_eq!(legacy.effective_upload_url(), DEFAULT_TELEMETRY_UPLOAD_URL);
    assert_eq!(legacy.effective_networks().len(), 1);
    assert_eq!(legacy.effective_networks()[0].ssid, "LegacyHome");
    assert_eq!(
        legacy.effective_networks()[0].mode,
        WifiConnectMode::AutoOnPark
    );

    // 2. UTF-8 emoji SSID `🍂` and curly-apostrophe iPhone hotspot render as unquoted hex!
    let emoji_net = SavedWifiNetwork {
        id: "slot-1".to_string(),
        ssid: "🍂".to_string(),
        mode: WifiConnectMode::AutoOnPark,
        auth: WifiAuth::WpaPsk {
            psk: "AutumnLeaves2026".to_string(),
        },
    };
    let emoji_conf = emoji_net.render_wpa_supplicant_conf("US").unwrap();
    assert!(emoji_conf.contains("    ssid=f09f8d82\n"));
    assert!(!emoji_conf.contains("ssid=\""));

    let home_prof = HomeWifiProfile::new("🍂", "AutumnLeaves2026", "wlan0");
    assert!(
        home_prof
            .render_wpa_supplicant_conf()
            .unwrap()
            .contains("    ssid=f09f8d82\n")
    );

    let hotspot = SavedWifiNetwork {
        id: "slot-2".to_string(),
        ssid: "Alex\u{2019}s iPhone".to_string(),
        mode: WifiConnectMode::OnDemandOnly,
        auth: WifiAuth::WpaPsk {
            psk: "HotspotSecret99".to_string(),
        },
    };
    let hs_conf = hotspot.render_wpa_supplicant_conf("US").unwrap();
    assert!(hs_conf.contains("    ssid=416c6578e2809973206950686f6e65\n"));

    // 3. AutoOnPark vs OnDemandOnly filtering: ACC-OFF NEVER probes OnDemandOnly hotspots!
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(emoji_net).unwrap();
    cfg.upsert_network(hotspot).unwrap();

    let visible = vec!["Alex\u{2019}s iPhone".to_string(), "🍂".to_string()];
    let auto_matches = cfg.match_visible_networks(&visible, true);
    assert_eq!(auto_matches.len(), 1);
    assert_eq!(auto_matches[0].ssid, "🍂");

    let demand_matches = cfg.match_visible_networks(&visible, false);
    assert_eq!(demand_matches.len(), 2);
    assert_eq!(demand_matches[0].ssid, "Alex\u{2019}s iPhone");
    assert_eq!(demand_matches[1].ssid, "🍂");

    // 4. Enforce 5-slot cap strictly (6th slot fails closed)
    for idx in 3..=5 {
        cfg.upsert_network(SavedWifiNetwork {
            id: format!("slot-{idx}"),
            ssid: format!("Net-{idx}"),
            mode: WifiConnectMode::AutoOnPark,
            auth: WifiAuth::WpaPsk {
                psk: "StrongPass1234".to_string(),
            },
        })
        .unwrap();
    }
    assert!(
        cfg.upsert_network(SavedWifiNetwork {
            id: "slot-6".to_string(),
            ssid: "Overflow".to_string(),
            mode: WifiConnectMode::AutoOnPark,
            auth: WifiAuth::WpaPsk {
                psk: "StrongPass1234".to_string(),
            },
        })
        .is_err()
    );
}

#[test]
fn eap_tls_peap_wpa_conf_cert_cap_and_cleanup_work_cleanly() {
    let td = TempDir::new("eap-certs");
    let state_dir = td.path().join("state");

    // Cert validation enforces <= 64 KiB cap and PEM/PKCS#12 structure
    let oversized = vec![b'A'; MAX_WIFI_CERT_BYTES + 1];
    assert!(store_wifi_cert(&state_dir, "slot-1", WifiCertKind::CaPem, &oversized).is_err());
    assert!(store_wifi_cert(&state_dir, "slot-1", WifiCertKind::CaPem, SAMPLE_KEY_PEM).is_err());
    assert!(store_wifi_cert(&state_dir, "slot-1", WifiCertKind::ClientPkcs12, b"not-der").is_err());

    let ca_path =
        store_wifi_cert(&state_dir, "slot-1", WifiCertKind::CaPem, SAMPLE_CA_PEM).unwrap();
    let p12_path = store_wifi_cert(
        &state_dir,
        "slot-1",
        WifiCertKind::ClientPkcs12,
        &sample_der_p12(),
    )
    .unwrap();
    assert_eq!(fs::metadata(&ca_path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&p12_path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(wifi_certs_dir(&state_dir)).unwrap().mode() & 0o777,
        0o700
    );

    let tls_p12 = SavedWifiNetwork {
        id: "slot-1".to_string(),
        ssid: "Corp-TLS".to_string(),
        mode: WifiConnectMode::AutoOnPark,
        auth: WifiAuth::EapTls {
            identity: "mazda3@example.org".to_string(),
            ca_cert_path: Some(ca_path.clone()),
            client_cert_path: p12_path.clone(),
            private_key_path: None,
            key_passphrase: Some("P12UnlockSecret".to_string()),
            domain_suffix_match: Some("radius.example.org".to_string()),
        },
    };
    let tls_dbg = format!("{tls_p12:?}");
    assert!(!tls_dbg.contains("P12UnlockSecret"));
    assert!(tls_dbg.contains("<redacted>"));

    let tls_conf = tls_p12.render_wpa_supplicant_conf("US").unwrap();
    assert!(tls_conf.contains("    key_mgmt=WPA-EAP\n"));
    assert!(tls_conf.contains("    eap=TLS\n"));
    assert!(tls_conf.contains("    identity=\"mazda3@example.org\"\n"));
    assert!(tls_conf.contains(&format!("    ca_cert=\"{}\"\n", ca_path.display())));
    assert!(tls_conf.contains(&format!("    private_key=\"{}\"\n", p12_path.display())));
    assert!(!tls_conf.contains("client_cert="));
    assert!(tls_conf.contains("    private_key_passwd=\"P12UnlockSecret\"\n"));
    assert!(tls_conf.contains("    domain_suffix_match=\"radius.example.org\"\n"));

    // Separate PEM client_cert + private_key + PEAP rendering
    let cli_pem = store_wifi_cert(
        &state_dir,
        "slot-2",
        WifiCertKind::ClientCertPem,
        SAMPLE_CLIENT_PEM,
    )
    .unwrap();
    let key_pem = store_wifi_cert(
        &state_dir,
        "slot-2",
        WifiCertKind::PrivateKeyPem,
        SAMPLE_KEY_PEM,
    )
    .unwrap();
    let tls_pem = SavedWifiNetwork {
        id: "slot-2".to_string(),
        ssid: "Lab-PEM".to_string(),
        mode: WifiConnectMode::AutoOnPark,
        auth: WifiAuth::EapTls {
            identity: "car@lab.example".to_string(),
            ca_cert_path: None,
            client_cert_path: cli_pem.clone(),
            private_key_path: Some(key_pem.clone()),
            key_passphrase: None,
            domain_suffix_match: None,
        },
    };
    let pem_conf = tls_pem.render_wpa_supplicant_conf("US").unwrap();
    assert!(pem_conf.contains(&format!("    client_cert=\"{}\"\n", cli_pem.display())));
    assert!(pem_conf.contains(&format!("    private_key=\"{}\"\n", key_pem.display())));

    let peap = SavedWifiNetwork {
        id: "slot-3".to_string(),
        ssid: "Campus-PEAP".to_string(),
        mode: WifiConnectMode::AutoOnPark,
        auth: WifiAuth::EapPeap {
            identity: "driver".to_string(),
            password: "PeapSecretPassword".to_string(),
            ca_cert_path: Some(ca_path.clone()),
            domain_suffix_match: Some("auth.example.edu".to_string()),
        },
    };
    assert!(!format!("{peap:?}").contains("PeapSecretPassword"));
    let peap_conf = peap.render_wpa_supplicant_conf("US").unwrap();
    assert!(peap_conf.contains("    eap=PEAP\n"));
    assert!(peap_conf.contains("    phase2=\"auth=MSCHAPV2\"\n"));
    assert!(peap_conf.contains("    password=\"PeapSecretPassword\"\n"));

    // WifiStaController connects a SavedWifiNetwork cleanly with firewall-before-link-up
    let mut ctrl = WifiStaController::new(MockWifiPlatform::default());
    let lease = ctrl
        .connect_saved_network(
            &peap,
            "wlan1",
            "US",
            StaFirewallPolicy::default(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(lease.iface, "wlan1");
    ctrl.teardown_and_restore_ap().unwrap();

    // Removing a slot removes its certs; forget_wifi_and_ssh_in_dir scrubs all remaining certs
    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(tls_p12).unwrap();
    cfg.upsert_network(tls_pem).unwrap();
    cfg.save_to_dir(&state_dir).unwrap();
    assert!(
        cfg.remove_network_in_dir("slot-1", Some(&state_dir))
            .unwrap()
    );
    assert!(!ca_path.exists() && !p12_path.exists());
    assert!(cli_pem.exists() && key_pem.exists());

    cfg.forget_wifi_and_ssh_in_dir(&state_dir).unwrap();
    assert!(!cli_pem.exists() && !key_pem.exists());
    assert!(cfg.saved_networks.is_empty());
}

#[test]
fn s3_public_put_uploader_privacy_scrubber_and_bounded_summary_json() {
    let mut cfg = DevSyncConfig::default();
    let dev_id = cfg.ensure_device_id().unwrap().to_string();
    validate_uuid_v4(&dev_id).unwrap();
    let rotated = cfg.reset_device_id().unwrap();
    validate_uuid_v4(&rotated).unwrap();
    assert_ne!(dev_id, rotated);

    // 1. S3-compatible URL construction: PUT <base>/<device_id>/<unix_ts>-<ver>.tar.gz
    let fname = format_s3_bundle_filename(1_735_518_000, "2.0.0-rc7");
    assert_eq!(fname, "1735518000-2.0.0-rc7.tar.gz");
    let url = build_s3_object_url(DEFAULT_TELEMETRY_UPLOAD_URL, &rotated, &fname).unwrap();
    assert_eq!(
        url,
        format!(
            "https://telemetry.greenlight.harding.dev/v1/upload/{rotated}/1735518000-2.0.0-rc7.tar.gz"
        )
    );

    // 2. Live HTTP S3-PUT check against loopback server returning 204 No Content
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv_thread = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut buf = vec![0u8; 4096];
        let n = sock.read(&mut buf).unwrap();
        let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
        sock.write_all(
            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
        req_str
    });

    let mut uploader = HttpLogUploader::new(HttpUploadConfig {
        method: UploadMethod::PutDeviceScoped,
        url_policy: UploadUrlPolicy::AllowLoopbackForTests,
        device_id: Some(rotated.clone()),
        os_version: "2.0.0-rc7".to_string(),
        ..HttpUploadConfig::default()
    });
    let receipt = uploader
        .upload_bundle(
            &format!("http://127.0.0.1:{port}/v1/upload/"),
            &fname,
            b"fake-gzip-bytes",
            Some("tok_s3_public"),
        )
        .unwrap();
    assert_eq!(receipt.status, 204);
    let captured = srv_thread.join().unwrap();
    assert!(captured.starts_with(&format!("PUT /v1/upload/{rotated}/{fname} HTTP/1.1\r\n")));
    let lower = captured.to_ascii_lowercase();
    assert!(lower.contains(&format!("x-greenlight-device-id: {rotated}")));
    assert!(lower.contains("x-greenlight-version: 2.0.0-rc7"));
    assert!(lower.contains("authorization: bearer tok_s3_public"));

    // 3. On-car public-upload privacy scrubber: GPS, phone names, SSIDs, VIN, salted MAC hash
    let raw_log = b"$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47 $GPRMC,123519,A,4807.039,N,01131.001,E,022.4,084.4,230394,,,*6A\n\
        fix lat=37.774929 lon=-122.419416 speed=45\n\
        connected phone_name=\"Alice's iPhone\" mac=AA:BB:CC:DD:EE:FF\n\
        peer Alice\xe2\x80\x99s iPhone rejoined on AA:BB:CC:DD:EE:FF\n\
        sta connected to \xf0\x9f\x8d\x82 wifi_ssid=\"GarageSecret\" ap_ssid=\"MZD-AP\"\n\
        vin=JM1BM1V75G1234567 psk=\"MustAlwaysScrub\"\n";

    let pcfg = PrivacyScrubConfig {
        enabled: true,
        known_ssids: vec!["🍂".to_string(), "GarageSecret".to_string()],
        mac_hash_salt: rotated.clone(),
    };
    let scrubbed = String::from_utf8(scrub_public_log_bytes(raw_log, &pcfg)).unwrap();
    for leak in [
        "4807.038",
        "4807.039",
        "37.774929",
        "-122.419416",
        "Alice's iPhone",
        "Alice\u{2019}s iPhone",
        "AA:BB:CC:DD:EE:FF",
        "🍂",
        "GarageSecret",
        "JM1BM1V75G1234567",
        "MustAlwaysScrub",
    ] {
        assert!(!scrubbed.contains(leak), "PII {leak:?} leaked: {scrubbed}");
    }
    let expected_mac_hash = hash_mac_address("AA:BB:CC:DD:EE:FF", &rotated);
    assert!(expected_mac_hash.starts_with("bt#"));
    assert_eq!(scrubbed.matches(&expected_mac_hash).count(), 2);
    assert!(scrubbed.contains("ap_ssid=\"MZD-AP\""));

    // Even when privacy toggle is OFF, secrets (psk) are STILL unconditionally redacted!
    let off_scrubbed = String::from_utf8(scrub_public_log_bytes(
        raw_log,
        &PrivacyScrubConfig {
            enabled: false,
            ..pcfg
        },
    ))
    .unwrap();
    assert!(!off_scrubbed.contains("MustAlwaysScrub"));
    assert!(off_scrubbed.contains("37.774929"));

    // 4. RAM .tar.gz includes compact <= 2 KiB `summary.json`
    let td = TempDir::new("summary-json");
    let tmp = td.path().join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    fs::write(tmp.join("mzdd.log"), "lat=41.8781 lon=-87.6298 ok\n").unwrap();
    fs::write(tmp.join("crash-vpu-01.txt"), "fault\n").unwrap();
    let sources = LogBundleSources {
        tmp_dir: tmp,
        guest_logs_dir: td.path().join("no-guest"),
        shutdown_tail_dir: td.path().join("no-tail"),
        run_live_commands: false,
        device_id: Some(rotated.clone()),
        os_version: "2.0.0-rc7".to_string(),
        ..LogBundleSources::default()
    };
    let bundle = build_ram_log_bundle(&sources).unwrap();
    let entries = extract_tar_gz(&bundle.gz_bytes);
    let summary_bytes = entries.get("summary.json").expect("summary.json present");
    assert!(summary_bytes.len() <= MAX_SUMMARY_JSON_BYTES);
    let summary_val: serde_json::Value = serde_json::from_slice(summary_bytes).unwrap();
    assert_eq!(summary_val["schema"], 1);
    assert_eq!(summary_val["device_id"], rotated);
    assert_eq!(summary_val["crash_count"], 1);
    assert_eq!(summary_val["privacy_scrubbed"], true);
    let mzdd_text = String::from_utf8_lossy(&entries["logs/mzdd.log"]);
    assert!(!mzdd_text.contains("41.8781"));
}

#[test]
fn iw_scan_parser_unescapes_utf8_and_filters_mzd_ap() {
    assert_eq!(DEFAULT_SETUP_SERVER_PORT, 80);
    assert_eq!(
        default_setup_bind_addr(),
        SocketAddr::new(IpAddr::V4(CARPLAY_AP_IP), 80)
    );

    let iw_out = "\
BSS 00:11:22:33:44:55(on wlan0)
\tsignal: -48.00 dBm
\tSSID: MZD-AP
BSS 66:77:88:99:aa:bb(on wlan0)
\tsignal: -65.00 dBm
\tSSID: Work-8021X
BSS cc:dd:ee:ff:00:11(on wlan0)
\tsignal: -42.00 dBm
\tSSID: \\xf0\\x9f\\x8d\\x82
";
    assert_eq!(parse_iw_scan_ssids(iw_out), vec!["🍂", "Work-8021X"]);
}

#[test]
fn companion_server_path_token_cookie_csrf_api_and_eap_tls_upload() {
    let td = TempDir::new("companion-api");
    let state_dir = td.path().join("state");
    let tmp_logs = td.path().join("tmp-logs");
    fs::create_dir_all(&tmp_logs).unwrap();
    fs::write(tmp_logs.join("mzdd.log"), "boot_ok=1 psk=\"HideMe\"\n").unwrap();

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: Duration::from_secs(30),
            state_dir: Some(state_dir.clone()),
            log_sources: Some(LogBundleSources {
                tmp_dir: tmp_logs,
                guest_logs_dir: td.path().join("none"),
                shutdown_tail_dir: td.path().join("none2"),
                run_live_commands: false,
                ..LogBundleSources::default()
            }),
            status: CompanionStatusSnapshot {
                queued_logs_count: 2,
                queued_logs_bytes: 2048,
                last_sync_label: "2m ago".to_string(),
                os_version: "2.0.0-rc7".to_string(),
                vip_link_label: "Online".to_string(),
                wifi_scan_iface: None,
            },
            wifi_scanner: Some(Arc::new(|| {
                vec!["🍂".to_string(), "HomeNet-8021X".to_string()]
            })),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();

    let addr = srv.bind_addr();
    let tok = srv.token().to_string();
    assert_eq!(tok.len(), SHORT_TOKEN_LEN);
    assert!(
        tok.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    );
    assert!(srv.setup_url().starts_with("HTTP://"));
    assert!(srv.setup_url().ends_with(&format!("/{tok}")));

    // 2. Unauthenticated `/api/state` rejected with 403
    let (st_noauth, _, _) = raw_http_bytes(addr, b"GET /api/state HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(st_noauth, 403);

    // 3. Path token exchange: `GET /<TOKEN>` -> `302 /` + `HttpOnly; SameSite=Strict` cookie
    let (st_tok, head_tok, _) = raw_http_bytes(
        addr,
        format!("GET /{tok} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_tok, 302);
    assert!(head_tok.contains("Location: /\r\n"));
    let cookie_line = head_tok
        .lines()
        .find(|l| l.starts_with("Set-Cookie: gl_session="))
        .expect("Set-Cookie header");
    assert!(cookie_line.contains("HttpOnly"));
    assert!(cookie_line.contains("SameSite=Strict"));
    let cookie = cookie_line
        .strip_prefix("Set-Cookie: ")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert_eq!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ClientConnected
    );

    // 4. `GET /` with session cookie & `Accept-Encoding: gzip` returns quiet Kodo Companion HTML
    let (st_ui, head_ui, body_ui) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nAccept-Encoding: gzip\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_ui, 200);
    assert!(head_ui.contains("Content-Encoding: gzip\r\n"));
    let mut ui_html = String::new();
    GzDecoder::new(&body_ui[..])
        .read_to_string(&mut ui_html)
        .unwrap();
    assert!(ui_html.contains("<h1 class=\"title\">Greenlight</h1>"));
    assert!(ui_html.contains("Custom Server (Advanced)"));
    assert!(ui_html.contains("Download Latest Flight Log"));
    assert!(!ui_html.contains('\u{2014}'));

    // 5. `GET /api/state` returns CSRF token; `GET /api/wifi/scan` returns scanned SSIDs
    let (st_s, _, body_s) = raw_http_bytes(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_s, 200);
    let state_json: serde_json::Value = serde_json::from_slice(&body_s).unwrap();
    let csrf = state_json["csrf_token"].as_str().unwrap().to_string();
    assert_eq!(state_json["queued_logs_count"], 2);

    let (st_scan, _, body_scan) = raw_http_bytes(
        addr,
        format!("GET /api/wifi/scan HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_scan, 200);
    let scan_val: serde_json::Value = serde_json::from_slice(&body_scan).unwrap();
    assert_eq!(scan_val["ssids"][0], "🍂");

    // 6. Missing CSRF header fails closed (403); valid CSRF adds 802.1X EAP-TLS slot with certs!
    let add_json = serde_json::json!({
        "id": "slot-1",
        "ssid": "🍂",
        "mode": "auto_on_park",
        "auth_type": "eap_tls",
        "identity": "car@example.org",
        "ca_cert_b64": base64_encode(SAMPLE_CA_PEM),
        "client_pkcs12_b64": base64_encode(&sample_der_p12()),
        "key_passphrase": "TopSecretP12",
        "domain_suffix_match": "radius.example.org"
    })
    .to_string();
    let (st_nocsrf, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{add_json}",
            add_json.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_nocsrf, 403);

    let (st_add, _, body_add) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{add_json}",
            add_json.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_add, 200);
    let add_resp_text = String::from_utf8(body_add).unwrap();
    assert!(!add_resp_text.contains("TopSecretP12"));
    assert!(add_resp_text.contains("802.1X TLS"));
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));

    srv.shutdown();
}

#[test]
fn companion_server_handles_multipart_certs_delete_settings_upload_now_and_log_download() {
    let td = TempDir::new("companion-mp");
    let state_dir = td.path().join("state");
    let tmp_logs = td.path().join("tmp-logs");
    fs::create_dir_all(&tmp_logs).unwrap();
    fs::write(tmp_logs.join("mzdd.log"), "boot_ok=1 psk=\"HideMe\"\n").unwrap();

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: Duration::from_secs(30),
            state_dir: Some(state_dir.clone()),
            log_sources: Some(LogBundleSources {
                tmp_dir: tmp_logs,
                guest_logs_dir: td.path().join("none"),
                shutdown_tail_dir: td.path().join("none2"),
                run_live_commands: false,
                ..LogBundleSources::default()
            }),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let tok = srv.token().to_string();
    let (st_tok, head_tok, _) = raw_http_bytes(
        addr,
        format!("GET /{tok} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_tok, 302);
    let cookie = head_tok
        .lines()
        .find(|l| l.starts_with("Set-Cookie: gl_session="))
        .unwrap()
        .strip_prefix("Set-Cookie: ")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let _ = srv.recv_event_timeout(Duration::from_secs(2)).unwrap();

    let (_, _, body_s) = raw_http_bytes(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n").as_bytes(),
    );
    let state_json: serde_json::Value = serde_json::from_slice(&body_s).unwrap();
    let csrf = state_json["csrf_token"].as_str().unwrap().to_string();

    // Multipart/form-data cert upload + DELETE cleanup + settings + upload-now + log download
    let mp_body = build_multipart_network_body();
    let (st_mp, _, _) = raw_http_bytes(
        addr,
        [
            format!(
                "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: multipart/form-data; boundary=GLBOUND\r\nContent-Length: {}\r\n\r\n",
                mp_body.len()
            )
            .into_bytes(),
            mp_body,
        ]
        .concat()
        .as_slice(),
    );
    assert_eq!(st_mp, 200);
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));
    assert!(
        wifi_certs_dir(&state_dir)
            .join("slot_slot-2_ca.pem")
            .exists()
    );

    let (st_del, _, _) = raw_http_bytes(
        addr,
        format!("DELETE /api/networks/slot-2 HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_del, 200);
    assert!(
        !wifi_certs_dir(&state_dir)
            .join("slot_slot-2_ca.pem")
            .exists()
    );
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));

    let set_body = r#"{"auto_download_updates":false,"share_diagnostics":false,"upload_url":"http://10.0.0.50:8788/upload"}"#;
    let (st_set, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/settings HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{set_body}",
            set_body.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_set, 200);
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));

    let (st_up, _, _) = raw_http_bytes(
        addr,
        format!("POST /api/upload-now HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Length: 0\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_up, 200);
    assert_eq!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::UploadNowRequested
    );

    let (st_log, head_log, body_log) = raw_http_bytes(
        addr,
        format!("GET /api/logs/latest HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_log, 200);
    assert!(head_log.contains("Content-Type: application/gzip\r\n"));
    let log_entries = extract_tar_gz(&body_log);
    assert!(log_entries.contains_key("summary.json"));
    assert!(log_entries.contains_key("meta.json"));
    assert!(!String::from_utf8_lossy(&log_entries["logs/mzdd.log"]).contains("HideMe"));

    srv.shutdown();
}

#[test]
fn companion_server_locks_out_after_10_failed_token_attempts() {
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: Duration::from_secs(30),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let real_tok = srv.token().to_string();

    // Safari auto-probes (apple-touch-icon*.png, favicon.ico) return 404 and do NOT burn lockout!
    for probe in [
        "/favicon.ico",
        "/apple-touch-icon.png",
        "/apple-touch-icon-180x180.png",
    ] {
        let (st, _, _) = raw_http_bytes(
            addr,
            format!("GET {probe} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
        );
        assert_eq!(st, 404);
    }

    for attempt in 1..=MAX_FAILED_TOKEN_ATTEMPTS {
        let (st, _, _) = raw_http_bytes(addr, b"GET /WRONGTOK HTTP/1.1\r\nHost: x\r\n\r\n");
        if attempt < MAX_FAILED_TOKEN_ATTEMPTS {
            assert_eq!(st, 403);
        } else {
            assert_eq!(st, 429);
        }
    }

    // Even the REAL token is now permanently locked out until setup restarts on dash!
    let (st_locked, _, _) = raw_http_bytes(
        addr,
        format!("GET /{real_tok} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_locked, 429);
    srv.shutdown();
}

#[test]
fn companion_server_rejects_bare_pem_without_key_and_prunes_stale_certs() {
    let td = TempDir::new("companion-cert-hygiene");
    let state_dir = td.path().join("state");

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: Duration::from_secs(30),
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let tok = srv.token().to_string();
    let (st_tok, head_tok, _) = raw_http_bytes(
        addr,
        format!("GET /{tok} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_tok, 302);
    let cookie = head_tok
        .lines()
        .find(|l| l.starts_with("Set-Cookie: gl_session="))
        .unwrap()
        .strip_prefix("Set-Cookie: ")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let _ = srv.recv_event_timeout(Duration::from_secs(2)).unwrap();
    let (_, _, body_s) = raw_http_bytes(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n").as_bytes(),
    );
    let csrf = serde_json::from_slice::<serde_json::Value>(&body_s).unwrap()["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Bare PEM client_cert without private_key fails closed AND leaves ZERO orphan certs!
    let bad_pem = serde_json::json!({
        "id": "slot-1",
        "ssid": "BadPem",
        "mode": "auto_on_park",
        "auth_type": "eap_tls",
        "identity": "car@example.org",
        "ca_cert_b64": base64_encode(SAMPLE_CA_PEM),
        "client_cert_b64": base64_encode(SAMPLE_CLIENT_PEM)
    })
    .to_string();
    let (st_bad, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{bad_pem}",
            bad_pem.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_bad, 400);
    assert!(!wifi_certs_dir(&state_dir).exists());

    // 2. Save valid EAP-PEAP with CA cert, then switch same slot to WPA-PSK -> CA cert is pruned!
    let peap = serde_json::json!({
        "id": "slot-1",
        "ssid": "CampusNet",
        "mode": "auto_on_park",
        "auth_type": "eap_peap",
        "identity": "alice",
        "password": "CampusPassword123",
        "ca_cert_b64": base64_encode(SAMPLE_CA_PEM)
    })
    .to_string();
    let (st_peap, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{peap}",
            peap.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_peap, 200);
    assert!(
        wifi_certs_dir(&state_dir)
            .join("slot_slot-1_ca.pem")
            .exists()
    );

    let psk = serde_json::json!({
        "id": "slot-1",
        "ssid": "CampusNet",
        "mode": "auto_on_park",
        "auth_type": "wpa_psk",
        "psk": "HomePassphrase123"
    })
    .to_string();
    let (st_psk, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{psk}",
            psk.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_psk, 200);
    assert!(
        !wifi_certs_dir(&state_dir)
            .join("slot_slot-1_ca.pem")
            .exists()
    );

    srv.shutdown();
}

fn build_multipart_network_body() -> Vec<u8> {
    let mut b = Vec::new();
    let push_field = |dst: &mut Vec<u8>, name: &str, val: &[u8]| {
        dst.extend_from_slice(
            format!("--GLBOUND\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                .as_bytes(),
        );
        dst.extend_from_slice(val);
        dst.extend_from_slice(b"\r\n");
    };
    push_field(&mut b, "id", b"slot-2");
    push_field(&mut b, "ssid", b"Corp-Multipart");
    push_field(&mut b, "mode", b"on_demand_only");
    push_field(&mut b, "auth_type", b"eap_peap");
    push_field(&mut b, "identity", b"user1");
    push_field(&mut b, "password", b"MultipartPass123");
    push_field(&mut b, "ca_cert", SAMPLE_CA_PEM);
    b.extend_from_slice(b"--GLBOUND--\r\n");
    b
}
