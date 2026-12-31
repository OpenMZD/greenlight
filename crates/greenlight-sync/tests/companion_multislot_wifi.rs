// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for Zero-USB Kodo Companion upgrades:
//! - HomeLink-style multi-slot WPA2-PSK Wi-Fi (5 slots), backward-compatible legacy
//!   deserialization, UTF-8 emoji hex SSID rendering, `AutoOnPark` vs `OnDemandOnly` filtering
//! - Unified S3-compatible public-PUT uploader (`PUT <base>/<device_id>/<ts>-<ver>.tar.gz`),
//!   on-car privacy scrubber (GPS, names, SSIDs, salted MAC hash), and `<= 2 KiB` `summary.json`
//! - Quiet Kodo Obsidian Mobile Companion Server (direct bookmarkable `HTTP://192.168.100.1`,
//!   same-origin Host/Origin/Sec-Fetch-Site + `application/json` enforcement, WPA2-PSK-only
//!   manual Wi-Fi form, live RAM log download, and STA away-from-home `iw` SSID unescaping)

mod common;

use flate2::read::GzDecoder;
use greenlight_sync::{
    CARPLAY_AP_IP, CompanionEvent, CompanionStatusSnapshot, DEFAULT_SETUP_SERVER_PORT,
    DEFAULT_TELEMETRY_UPLOAD_URL, DevSyncConfig, HomeWifiProfile, HttpLogUploader,
    HttpUploadConfig, LogBundleSources, LogUploader, MAX_SUMMARY_JSON_BYTES, MockWifiPlatform,
    PrivacyScrubConfig, SavedWifiNetwork, SetupServerConfig, SetupServerHandle, StaFirewallPolicy,
    UploadMethod, UploadUrlPolicy, WifiAuth, WifiConnectMode, WifiStaController,
    build_ram_log_bundle, build_s3_object_url, default_setup_bind_addr, format_companion_sync_age,
    format_s3_bundle_filename, hash_mac_address, is_default_telemetry_url, parse_iw_scan_ssids,
    scrub_public_log_bytes, validate_upload_url, validate_uuid_v4,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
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

fn raw_http_bytes(addr: SocketAddr, req: &[u8]) -> (u16, String, Vec<u8>) {
    common::raw_http_exchange_bytes(addr, req, Duration::from_secs(3), false)
}

fn extract_tar_gz(gz: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut archive = tar::Archive::new(GzDecoder::new(gz));
    let mut out = BTreeMap::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let path = entry.path().unwrap().to_string_lossy().into_owned();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        out.insert(path, bytes);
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
fn saved_wpa2_psk_connect_and_forget_work_cleanly() {
    let td = TempDir::new("wpa2-saved");
    let state_dir = td.path().join("state");

    let home = SavedWifiNetwork {
        id: "slot-1".to_string(),
        ssid: "Garage-24G".to_string(),
        mode: WifiConnectMode::AutoOnPark,
        auth: WifiAuth::WpaPsk {
            psk: "GarageSecret2026".to_string(),
        },
    };
    let dbg = format!("{home:?}");
    assert!(!dbg.contains("GarageSecret2026"));
    assert!(dbg.contains("<redacted>"));
    let conf = home.render_wpa_supplicant_conf("US").unwrap();
    assert!(conf.contains("    key_mgmt=WPA-PSK\n"));
    assert!(conf.contains("    proto=RSN\n"));
    assert!(conf.contains("    pairwise=CCMP\n"));
    assert!(conf.contains("    group=CCMP\n"));

    let mut ctrl = WifiStaController::new(MockWifiPlatform::default());
    let lease = ctrl
        .connect_saved_network(
            &home,
            "wlan1",
            "US",
            StaFirewallPolicy::default(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(lease.iface, "wlan1");
    ctrl.teardown_and_restore_ap().unwrap();

    let mut cfg = DevSyncConfig::default();
    cfg.upsert_network(home).unwrap();
    cfg.save_to_dir(&state_dir).unwrap();
    assert!(
        cfg.remove_network_in_dir("slot-1", Some(&state_dir))
            .unwrap()
    );
    assert!(cfg.saved_networks.is_empty());
    cfg.forget_wifi_in_dir(&state_dir).unwrap();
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

fn assert_redesigned_companion_ui_html(ui_html: &str) {
    assert!(ui_html.contains("<h1 class=\"brand-title\">Greenlight</h1>"));
    assert!(ui_html.contains("Custom Server"));
    assert!(ui_html.contains("Save Flight Log (.tar.gz)"));
    assert!(ui_html.contains("Scrub Personal Info"));
    assert!(ui_html.contains("Join Automatically When Parked"));
    assert!(ui_html.contains("Requires 2.4 GHz WPA2 (not WPA3-only or 5 GHz)."));
    assert!(ui_html.contains("Add Network"));
    assert!(!ui_html.contains("role=\"tablist\""));
    assert!(!ui_html.contains("Vehicle Profile"));
    assert!(!ui_html.contains('\u{2014}'));
    assert!(!ui_html.contains("csrf_token"));
    assert!(!ui_html.contains("X-CSRF-Token"));
    // Zero Wi-Fi scan or 802.1X enterprise cert controls remain in Companion UI.
    for removed in [
        "/api/wifi/scan",
        "Nearby Networks",
        "btn-refresh",
        "eap_tls",
        "eap_peap",
        "cert-section",
        "Client Certificate",
        "CA Certificate",
        "/api/upload-now",
    ] {
        assert!(
            !ui_html.contains(removed),
            "Companion HTML must not contain removed {removed:?}"
        );
    }
    // Real-iPhone UX invariants: 17 px inputs (no Safari auto-zoom), Show/Hide password toggles,
    // centered delete confirmation dialog, keyboard attrs, and friendly disconnect message.
    assert!(ui_html.contains("font-size: 17px;"));
    assert!(ui_html.contains("autocapitalize=\"none\" autocorrect=\"off\" spellcheck=\"false\""));
    assert!(ui_html.contains("class=\"pw-btn\""));
    assert!(ui_html.contains("id=\"del-modal\""));
    assert!(ui_html.contains("Disconnected from car. Re-open Wi-Fi Setup on the dash."));
    // Phone LTE diagnostics relay markers.
    for relay in [
        "Send Diagnostics",
        "without interrupting CarPlay",
        "/api/logs/relay-meta",
        "/api/logs/latest",
        "/api/logs/relay-complete",
        "X-Greenlight-Device-Id",
        "X-Greenlight-Version",
        "xhr.withCredentials = false;",
    ] {
        assert!(ui_html.contains(relay), "Companion HTML missing {relay:?}");
    }
}

#[test]
fn companion_server_direct_http_ui_ux_and_wpa2_psk_save() {
    let td = TempDir::new("companion-api");
    let state_dir = td.path().join("state");
    let tmp_logs = td.path().join("tmp-logs");
    fs::create_dir_all(&tmp_logs).unwrap();
    fs::write(tmp_logs.join("mzdd.log"), "boot_ok=1 psk=\"HideMe\"\n").unwrap();

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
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
                ..CompanionStatusSnapshot::default()
            },
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();

    let addr = srv.bind_addr();
    assert_eq!(srv.setup_url(), format!("HTTP://{addr}"));

    // 1. Direct `GET /` with `Accept-Encoding: gzip` returns 200 OK Kodo Companion HTML immediately
    //    with zero tokens/cookies/redirects, emitting ClientConnected once!
    let (st_ui, head_ui, body_ui) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\nAccept-Encoding: gzip\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_ui, 200);
    assert!(head_ui.contains("Content-Encoding: gzip\r\n"));
    assert!(!head_ui.contains("Set-Cookie:"));
    let mut ui_html = String::new();
    GzDecoder::new(&body_ui[..])
        .read_to_string(&mut ui_html)
        .unwrap();
    assert_redesigned_companion_ui_html(&ui_html);
    assert_eq!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ClientConnected
    );

    // 2. `GET /api/state` exposes metadata with zero csrf_token/can_scan_wifi; removed
    //    `GET /api/wifi/scan` returns 404.
    let (st_s, _, body_s) = raw_http_bytes(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_s, 200);
    let state_json: serde_json::Value = serde_json::from_slice(&body_s).unwrap();
    assert!(state_json.get("csrf_token").is_none());
    assert!(state_json.get("can_scan_wifi").is_none());
    assert_eq!(state_json["queued_logs_count"], 2);

    let (st_scan, _, _) = raw_http_bytes(
        addr,
        format!("GET /api/wifi/scan HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_scan, 404);

    // 3. Cross-origin POST rejected with 403; 802.1X auth_type rejected with 400; valid WPA2-PSK succeeds!
    let add_json = serde_json::json!({
        "id": "slot-1",
        "ssid": "🍂",
        "mode": "auto_on_park",
        "auth_type": "wpa_psk",
        "psk": "TopSecretPass123"
    })
    .to_string();
    let (st_xorigin, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{add_json}",
            add_json.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_xorigin, 403);

    for bad_auth in ["eap_tls", "eap_peap"] {
        let bad_body = serde_json::json!({
            "id": "slot-1",
            "ssid": "CorpNet",
            "mode": "auto_on_park",
            "auth_type": bad_auth,
            "psk": "TopSecretPass123"
        })
        .to_string();
        let (st_bad, _, _) = raw_http_bytes(
            addr,
            format!(
                "POST /api/networks HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{bad_body}",
                bad_body.len()
            )
            .as_bytes(),
        );
        assert_eq!(st_bad, 400, "{bad_auth} must be rejected");
    }

    let (st_add, _, body_add) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{add_json}",
            add_json.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_add, 200);
    let add_resp_text = String::from_utf8(body_add).unwrap();
    assert!(!add_resp_text.contains("TopSecretPass123"));
    assert!(add_resp_text.contains("WPA2-PSK"));
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));

    srv.shutdown();
}

#[test]
fn companion_server_handles_delete_settings_and_log_download() {
    let td = TempDir::new("companion-api-2");
    let state_dir = td.path().join("state");
    let tmp_logs = td.path().join("tmp-logs");
    fs::create_dir_all(&tmp_logs).unwrap();
    fs::write(tmp_logs.join("mzdd.log"), "boot_ok=1 psk=\"HideMe\"\n").unwrap();

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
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

    let (st_state, _, _) = raw_http_bytes(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_state, 200);
    assert_eq!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ClientConnected
    );

    // Save WPA2-PSK slot + DELETE + settings + log download
    let psk_body = serde_json::json!({
        "id": "slot-2",
        "ssid": "Home-Json",
        "mode": "on_demand_only",
        "auth_type": "wpa_psk",
        "psk": "JsonPass123"
    })
    .to_string();
    let (st_add, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{psk_body}",
            psk_body.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_add, 200);
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));

    let (st_del, _, _) = raw_http_bytes(
        addr,
        format!("DELETE /api/networks/slot-2 HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_del, 200);
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));

    let set_body = r#"{"auto_download_updates":false,"share_diagnostics":false,"upload_url":"http://10.0.0.50:8788/upload"}"#;
    let (st_set, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/settings HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{set_body}",
            set_body.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_set, 200);
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(_)
    ));

    // Legacy POST /api/upload-now is removed (Companion now relays via phone LTE/5G).
    let (st_old_up, _, _) = raw_http_bytes(
        addr,
        format!("POST /api/upload-now HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}")
            .as_bytes(),
    );
    assert_eq!(st_old_up, 404);

    let (st_done, _, _) = raw_http_bytes(
        addr,
        format!("POST /api/logs/relay-complete HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}")
            .as_bytes(),
    );
    assert_eq!(st_done, 200);
    assert_eq!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::DiagnosticsRelayed
    );

    let (st_log, head_log, body_log) = raw_http_bytes(
        addr,
        format!("GET /api/logs/latest HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_log, 200);
    assert!(head_log.contains("Content-Type: application/gzip\r\n"));
    let log_entries = extract_tar_gz(&body_log);
    assert!(log_entries.contains_key("summary.json"));
    assert!(log_entries.contains_key("meta.json"));
    assert!(!String::from_utf8_lossy(&log_entries["logs/mzdd.log"]).contains("HideMe"));

    srv.shutdown();
}

fn read_one_http_request(s: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut expected_total: Option<usize> = None;
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if expected_total.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let head = String::from_utf8_lossy(&raw[..pos]);
                    let cl = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    expected_total = Some(pos + 4 + cl);
                }
                if expected_total.is_some_and(|tot| raw.len() >= tot) {
                    break;
                }
            }
        }
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body = raw[split + 4..].to_vec();
    (head, body)
}

fn spawn_cors_preflight_and_put_sink() -> (SocketAddr, thread::JoinHandle<(String, String, Vec<u8>)>)
{
    let sink = TcpListener::bind("127.0.0.1:0").unwrap();
    let sink_addr = sink.local_addr().unwrap();
    let handle = thread::spawn(move || {
        // 1. CORS OPTIONS preflight (mirrors telemetry.greenlight.harding.dev edge 204).
        let (mut opt_stream, _) = sink.accept().unwrap();
        let (opt_head, _) = read_one_http_request(&mut opt_stream);
        let _ = opt_stream.write_all(
            b"HTTP/1.1 204 No Content\r\n\
              Access-Control-Allow-Origin: *\r\n\
              Access-Control-Allow-Methods: PUT, POST, OPTIONS\r\n\
              Access-Control-Allow-Headers: Content-Type, Authorization, X-Greenlight-Device-Id, X-Greenlight-Version\r\n\
              Connection: close\r\n\r\n",
        );
        let _ = opt_stream.flush();
        drop(opt_stream);

        // 2. Actual PUT bundle upload.
        let (mut put_stream, _) = sink.accept().unwrap();
        let (put_head, put_body) = read_one_http_request(&mut put_stream);
        let _ = put_stream.write_all(
            b"HTTP/1.1 201 Created\r\n\
              Access-Control-Allow-Origin: *\r\n\
              Content-Type: application/json\r\n\
              Content-Length: 11\r\n\
              Connection: close\r\n\r\n{\"ok\":true}",
        );
        let _ = put_stream.flush();
        (opt_head, put_head, put_body)
    });
    (sink_addr, handle)
}

#[test]
fn companion_lte_diag_relay_default_endpoint_persists_device_id_and_csp() {
    let td = TempDir::new("companion-lte-relay-default");
    let state_dir = td.path().join("state");
    let tmp_logs = td.path().join("tmp-logs");
    fs::create_dir_all(&tmp_logs).unwrap();
    fs::write(
        tmp_logs.join("mzdd.log"),
        "carplay_ok=1 psk=\"TopSecret\"\n",
    )
    .unwrap();

    // Default telemetry endpoint with ZERO saved Home Wi-Fi networks.
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            state_dir: Some(state_dir.clone()),
            log_sources: Some(LogBundleSources {
                tmp_dir: tmp_logs,
                guest_logs_dir: td.path().join("none-g"),
                shutdown_tail_dir: td.path().join("none-s"),
                run_live_commands: false,
                ..LogBundleSources::default()
            }),
            status: CompanionStatusSnapshot {
                os_version: "2.4.0".to_string(),
                ..CompanionStatusSnapshot::default()
            },
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // Companion HTML CSP pins connect-src strictly to 'self' and telemetry.greenlight.harding.dev.
    let (st_html, head_html, _) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_html, 200);
    assert!(
        head_html.contains(
            "Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self' https://telemetry.greenlight.harding.dev; img-src 'self' data:\r\n"
        ),
        "unexpected CSP header: {head_html}"
    );
    assert_eq!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ClientConnected
    );

    // First relay-meta assigns & persists UUIDv4 device_id without requiring saved Wi-Fi.
    let (st_m1, _, body_m1) = raw_http_bytes(
        addr,
        format!("POST /api/logs/relay-meta HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}")
            .as_bytes(),
    );
    assert_eq!(st_m1, 200);
    let m1: serde_json::Value = serde_json::from_slice(&body_m1).unwrap();
    let dev_id = m1["device_id"].as_str().unwrap().to_string();
    validate_uuid_v4(&dev_id).unwrap();
    let fname1 = m1["filename"].as_str().unwrap();
    assert!(fname1.ends_with("-2.4.0.tar.gz"), "got {fname1}");
    assert_eq!(m1["os_version"].as_str(), Some("2.4.0"));
    assert_eq!(
        m1["target_url"].as_str().unwrap(),
        format!("{DEFAULT_TELEMETRY_UPLOAD_URL}{dev_id}/{fname1}")
    );
    assert!(m1.get("bearer_token").is_none());
    let persisted = DevSyncConfig::load_from_dir(&state_dir).unwrap().unwrap();
    assert_eq!(persisted.device_id.as_deref(), Some(dev_id.as_str()));
    assert!(matches!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ConfigUpdated(c) if c.device_id.as_deref() == Some(dev_id.as_str())
    ));

    // Second relay-meta reuses persisted device_id with zero redundant ConfigUpdated events.
    let (st_m2, _, body_m2) = raw_http_bytes(
        addr,
        format!("POST /api/logs/relay-meta HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}")
            .as_bytes(),
    );
    assert_eq!(st_m2, 200);
    let m2: serde_json::Value = serde_json::from_slice(&body_m2).unwrap();
    assert_eq!(m2["device_id"].as_str(), Some(dev_id.as_str()));
    assert!(srv.try_recv_event().is_err());
    srv.shutdown();
}

#[test]
fn companion_lte_diag_relay_end_to_end_put_with_custom_server_and_token() {
    let td = TempDir::new("companion-lte-relay-e2e");
    let tmp_logs = td.path().join("tmp-logs");
    fs::create_dir_all(&tmp_logs).unwrap();
    fs::write(
        tmp_logs.join("mzdd.log"),
        "carplay_ok=1 psk=\"TopSecret\"\n",
    )
    .unwrap();

    let (sink_addr, sink_thread) = spawn_cors_preflight_and_put_sink();
    let mut custom_cfg = DevSyncConfig::default();
    custom_cfg.upload_url = Some(format!("http://{sink_addr}/v1/upload/"));
    custom_cfg.upload_bearer_token = Some("relay-tok-97".to_string());
    let srv2 = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            initial_config: custom_cfg,
            state_dir: None,
            log_sources: Some(LogBundleSources {
                tmp_dir: tmp_logs,
                guest_logs_dir: td.path().join("none-g2"),
                shutdown_tail_dir: td.path().join("none-s2"),
                run_live_commands: false,
                ..LogBundleSources::default()
            }),
            status: CompanionStatusSnapshot {
                os_version: "2.4.1".to_string(),
                ..CompanionStatusSnapshot::default()
            },
            upload_url_policy: UploadUrlPolicy::AllowLoopbackForTests,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr2 = srv2.bind_addr();

    // Custom server CSP pins connect-src strictly to 'self' + custom origin (NOT default telemetry!).
    let (st_h2, head_h2, _) = raw_http_bytes(
        addr2,
        format!("GET / HTTP/1.1\r\nHost: {addr2}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_h2, 200);
    assert!(
        head_h2.contains(&format!("connect-src 'self' http://{sink_addr};")),
        "custom origin missing from CSP: {head_h2}"
    );
    assert!(
        !head_h2.contains("telemetry.greenlight.harding.dev"),
        "default telemetry origin must not remain in CSP when Custom Server is active: {head_h2}"
    );

    let (st_rm, _, body_rm) = raw_http_bytes(
        addr2,
        format!("POST /api/logs/relay-meta HTTP/1.1\r\nHost: {addr2}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}")
            .as_bytes(),
    );
    assert_eq!(st_rm, 200);
    let rm: serde_json::Value = serde_json::from_slice(&body_rm).unwrap();
    let rm_dev = rm["device_id"].as_str().unwrap();
    let rm_ver = rm["os_version"].as_str().unwrap();
    let rm_tok = rm["bearer_token"].as_str().unwrap();
    let rm_target = rm["target_url"].as_str().unwrap();
    let rm_fname = rm["filename"].as_str().unwrap();
    validate_uuid_v4(rm_dev).unwrap();
    assert_eq!(rm_ver, "2.4.1");
    assert_eq!(rm_tok, "relay-tok-97");
    let expected_path = format!("/v1/upload/{rm_dev}/{rm_fname}");
    assert_eq!(rm_target, format!("http://{sink_addr}{expected_path}"));

    // Fetch bundle from car, run CORS OPTIONS preflight, then PUT directly to the telemetry sink.
    let (st_b, _, gz_bytes) = raw_http_bytes(
        addr2,
        format!("GET /api/logs/latest HTTP/1.1\r\nHost: {addr2}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_b, 200);
    let (st_opt, head_opt, _) = raw_http_bytes(
        sink_addr,
        format!(
            "OPTIONS {expected_path} HTTP/1.1\r\n\
             Host: {sink_addr}\r\n\
             Origin: http://greenlight.local\r\n\
             Access-Control-Request-Method: PUT\r\n\
             Access-Control-Request-Headers: content-type, authorization, x-greenlight-device-id, x-greenlight-version\r\n\
             Connection: close\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(st_opt, 204);
    assert!(head_opt.contains("Access-Control-Allow-Origin: *"));
    let mut put_req = format!(
        "PUT {expected_path} HTTP/1.1\r\n\
         Host: {sink_addr}\r\n\
         Origin: http://greenlight.local\r\n\
         Content-Type: application/gzip\r\n\
         X-Greenlight-Device-Id: {rm_dev}\r\n\
         X-Greenlight-Version: {rm_ver}\r\n\
         Authorization: Bearer {rm_tok}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        gz_bytes.len()
    )
    .into_bytes();
    put_req.extend_from_slice(&gz_bytes);
    let (st_put, _, _) = raw_http_bytes(sink_addr, &put_req);
    assert_eq!(st_put, 201);

    let (opt_head, sink_head, sink_body) = sink_thread.join().unwrap();
    assert!(opt_head.starts_with(&format!("OPTIONS {expected_path} HTTP/1.1")));
    assert!(sink_head.starts_with(&format!("PUT {expected_path} HTTP/1.1")));
    assert!(sink_head.contains(&format!("X-Greenlight-Device-Id: {rm_dev}")));
    assert!(sink_head.contains("X-Greenlight-Version: 2.4.1"));
    assert!(sink_head.contains("Authorization: Bearer relay-tok-97"));
    assert!(!sink_head.contains("X-Greenlight-Filename"));
    let uploaded_entries = extract_tar_gz(&sink_body);
    let uploaded_summary: serde_json::Value =
        serde_json::from_slice(&uploaded_entries["summary.json"]).unwrap();
    assert_eq!(uploaded_summary["device_id"].as_str(), Some(rm_dev));
    assert!(!String::from_utf8_lossy(&uploaded_entries["logs/mzdd.log"]).contains("TopSecret"));

    // Confirm completion updates last_sync_label in /api/state to "Just now".
    let (st_c, _, _) = raw_http_bytes(
        addr2,
        format!("POST /api/logs/relay-complete HTTP/1.1\r\nHost: {addr2}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}")
            .as_bytes(),
    );
    assert_eq!(st_c, 200);
    let (st_s2, _, body_s2) = raw_http_bytes(
        addr2,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr2}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_s2, 200);
    let s2_json: serde_json::Value = serde_json::from_slice(&body_s2).unwrap();
    assert_eq!(s2_json["last_sync_label"].as_str(), Some("Just now"));
    assert_eq!(s2_json["device_id"].as_str(), Some(rm_dev));

    srv2.shutdown();
}

fn post_json(addr: SocketAddr, path: &str, body: &str) -> (u16, serde_json::Value) {
    let (st, _, raw) = raw_http_bytes(
        addr,
        format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    (st, serde_json::from_slice(&raw).unwrap())
}

#[test]
fn companion_p1_bearer_token_clears_on_origin_switch_and_never_leaks_on_default_url() {
    assert!(is_default_telemetry_url(""));
    assert!(is_default_telemetry_url(DEFAULT_TELEMETRY_UPLOAD_URL));
    assert!(is_default_telemetry_url(
        "https://TELEMETRY.GREENLIGHT.HARDING.DEV:443/v1/upload"
    ));
    assert!(!is_default_telemetry_url(
        "https://private.example/v1/upload/"
    ));
    assert_eq!(
        validate_upload_url("http://10.0.0.50:80/upload")
            .unwrap()
            .origin_string(),
        "http://10.0.0.50"
    );

    let td = TempDir::new("companion-p1-tok-hygiene");
    let state_dir = td.path().join("state");
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state_dir: Some(state_dir),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // 1. Set Custom Server A + Bearer token -> CSP pins strictly to A, relay-meta returns token.
    let (st1, s1) = post_json(
        addr,
        "/api/settings",
        r#"{"upload_url":"https://private.example/v1/upload/","upload_bearer_token":"priv-tok-1"}"#,
    );
    assert_eq!(st1, 200);
    assert_eq!(s1["has_bearer_token"], true);
    let (_, head_a, _) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert!(head_a.contains("connect-src 'self' https://private.example;"));
    assert!(!head_a.contains("telemetry.greenlight.harding.dev"));
    let (_, rm1) = post_json(addr, "/api/logs/relay-meta", "{}");
    assert_eq!(rm1["bearer_token"].as_str(), Some("priv-tok-1"));

    // 2. Updating path on SAME origin with blank token preserves token.
    let (st2, s2) = post_json(
        addr,
        "/api/settings",
        r#"{"upload_url":"https://private.example/v2/upload/"}"#,
    );
    assert_eq!(st2, 200);
    assert_eq!(s2["has_bearer_token"], true);
    let (_, rm2) = post_json(addr, "/api/logs/relay-meta", "{}");
    assert_eq!(rm2["bearer_token"].as_str(), Some("priv-tok-1"));

    // 3. Switching to a DIFFERENT origin without supplying a new token MUST clear the old token!
    let (st3, s3) = post_json(
        addr,
        "/api/settings",
        r#"{"upload_url":"https://other.example/v1/upload/"}"#,
    );
    assert_eq!(st3, 200);
    assert_eq!(s3["has_bearer_token"], false);
    let (_, rm3) = post_json(addr, "/api/logs/relay-meta", "{}");
    assert!(rm3.get("bearer_token").is_none());

    // 4. Set token on other.example, then reset to uppercase/no-slash default URL WITHOUT
    //    clear_bearer_token -> normalizes to default and clears token unconditionally!
    let (st4, s4) = post_json(
        addr,
        "/api/settings",
        r#"{"upload_url":"https://other.example/v1/upload/","upload_bearer_token":"other-tok-2"}"#,
    );
    assert_eq!(st4, 200);
    assert_eq!(s4["has_bearer_token"], true);
    let (st5, s5) = post_json(
        addr,
        "/api/settings",
        r#"{"upload_url":"https://TELEMETRY.GREENLIGHT.HARDING.DEV/v1/upload"}"#,
    );
    assert_eq!(st5, 200);
    assert_eq!(s5["is_custom_upload_url"], false);
    assert_eq!(s5["has_bearer_token"], false);
    let (_, rm5) = post_json(addr, "/api/logs/relay-meta", "{}");
    assert!(rm5.get("bearer_token").is_none());
    srv.shutdown();

    // 5. Defense-in-depth: even a pre-seeded config with upload_url=None + stray token NEVER emits
    //    bearer_token in /api/logs/relay-meta or advertises has_bearer_token in /api/state!
    let mut stray_cfg = DevSyncConfig::default();
    stray_cfg.upload_bearer_token = Some("stale-leak-tok".to_string());
    let srv_stray = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            initial_config: stray_cfg,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr_s = srv_stray.bind_addr();
    let (_, _, st_body) = raw_http_bytes(
        addr_s,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr_s}\r\n\r\n").as_bytes(),
    );
    let st_json: serde_json::Value = serde_json::from_slice(&st_body).unwrap();
    assert_eq!(st_json["has_bearer_token"], false);
    let (_, rm_s) = post_json(addr_s, "/api/logs/relay-meta", "{}");
    assert!(rm_s.get("bearer_token").is_none());
    srv_stray.shutdown();
}

#[test]
fn companion_p2_csp_fails_closed_adopts_disk_device_id_and_ages_sync_label() {
    assert_eq!(
        format_companion_sync_age(Duration::from_secs(0)),
        "Just now"
    );
    assert_eq!(
        format_companion_sync_age(Duration::from_secs(59)),
        "Just now"
    );
    assert_eq!(
        format_companion_sync_age(Duration::from_secs(300)),
        "5m ago"
    );
    assert_eq!(
        format_companion_sync_age(Duration::from_secs(7200)),
        "2h ago"
    );

    // 1. Invalid custom upload_url under Strict policy must fail closed to connect-src 'self'.
    let mut bad_cfg = DevSyncConfig::default();
    bad_cfg.upload_url = Some("http://127.0.0.1:9999/v1/upload/".to_string());
    let srv_bad = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            initial_config: bad_cfg,
            upload_url_policy: UploadUrlPolicy::Strict,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr_bad = srv_bad.bind_addr();
    let (st_bad, head_bad, _) = raw_http_bytes(
        addr_bad,
        format!("GET / HTTP/1.1\r\nHost: {addr_bad}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_bad, 200);
    assert!(
        head_bad.contains("connect-src 'self'; img-src 'self' data:\r\n"),
        "invalid upload_url must fail closed to connect-src 'self', got: {head_bad}"
    );
    assert!(!head_bad.contains("telemetry.greenlight.harding.dev"));
    srv_bad.shutdown();

    // 2. Dual-radio device_id disk adoption: if daemon wrote UUID-A to dev-sync.json after
    //    SetupServer started with device_id=None, relay-meta & logs/latest adopt UUID-A verbatim!
    let td = TempDir::new("companion-p3-devid-adopt");
    let state_dir = td.path().join("state");
    let tmp_logs = td.path().join("tmp-logs");
    fs::create_dir_all(&tmp_logs).unwrap();
    fs::write(tmp_logs.join("mzdd.log"), "ok=1\n").unwrap();

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state_dir: Some(state_dir.clone()),
            log_sources: Some(LogBundleSources {
                tmp_dir: tmp_logs,
                guest_logs_dir: td.path().join("none-g"),
                shutdown_tail_dir: td.path().join("none-s"),
                run_live_commands: false,
                ..LogBundleSources::default()
            }),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    let mut disk_cfg = DevSyncConfig::default();
    let disk_uuid = disk_cfg.ensure_device_id().unwrap().to_string();
    disk_cfg.save_to_dir(&state_dir).unwrap();

    let (st_rm, rm) = post_json(addr, "/api/logs/relay-meta", "{}");
    assert_eq!(st_rm, 200);
    assert_eq!(rm["device_id"].as_str(), Some(disk_uuid.as_str()));
    assert_eq!(
        srv.recv_event_timeout(Duration::from_secs(2)).unwrap(),
        CompanionEvent::ClientConnected
    );
    assert!(
        srv.try_recv_event().is_err(),
        "adopting existing disk device_id must not emit a redundant ConfigUpdated"
    );
    let reloaded = DevSyncConfig::load_from_dir(&state_dir).unwrap().unwrap();
    assert_eq!(reloaded.device_id.as_deref(), Some(disk_uuid.as_str()));

    let (st_dl, _, gz) = raw_http_bytes(
        addr,
        format!("GET /api/logs/latest HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_dl, 200);
    let entries = extract_tar_gz(&gz);
    let summary: serde_json::Value = serde_json::from_slice(&entries["summary.json"]).unwrap();
    assert_eq!(summary["device_id"].as_str(), Some(disk_uuid.as_str()));
    srv.shutdown();
}

#[test]
fn companion_server_safari_probes_404_and_reopen_works_without_stale_session_errors() {
    let td = TempDir::new("companion-reopen");
    let state_dir = td.path().join("state");

    // 1. Start server #1 on an ephemeral port, verify Safari auto-probes return 404 cleanly.
    let srv1 = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv1.bind_addr();
    for probe in [
        "/favicon.ico",
        "/apple-touch-icon.png",
        "/apple-touch-icon-180x180.png",
    ] {
        let (st, _, _) = raw_http_bytes(
            addr,
            format!("GET {probe} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
        );
        assert_eq!(st, 404);
    }
    let (st_get1, _, _) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_get1, 200);
    srv1.shutdown();

    // 2. Re-open server #2 (simulating closing & re-opening Wi-Fi Setup on the dash while Safari
    //    stays open on http://192.168.100.1) -> immediate POST succeeds 200 with zero stale errors!
    let srv2 = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: addr,
            timeout: None,
            state_dir: Some(state_dir),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let (st_reload, _, _) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_reload, 200);
    let patch = r#"{"auto_download_updates":true}"#;
    let (st_mut, _, _) = raw_http_bytes(
        addr,
        format!(
            "POST /api/settings HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{patch}",
            patch.len()
        )
        .as_bytes(),
    );
    assert_eq!(st_mut, 200);
    srv2.shutdown();
}
