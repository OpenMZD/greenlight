// SPDX-License-Identifier: GPL-3.0-or-later
//! Targeted security, atomicity, privacy, and HTTP/multipart framing regression tests for the
//! Zero-USB Kodo Companion sync engine.

mod common;

use greenlight_sync::{
    DevSyncConfig, PrivacyScrubConfig, SavedWifiNetwork, SetupServerConfig, SetupServerHandle,
    WifiAuth, WifiCertKind, WifiConnectMode, base64_encode, scrub_public_log_bytes,
    store_wifi_cert, wifi_certs_dir,
};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static R2_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = R2_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("gl-sync-r2-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const CA_PEM_A: &[u8] = b"-----BEGIN CERTIFICATE-----\nMIIBCAA==\n-----END CERTIFICATE-----\n";
const CA_PEM_B: &[u8] = b"-----BEGIN CERTIFICATE-----\nMIIBCAB==\n-----END CERTIFICATE-----\n";
const CLIENT_PEM: &[u8] = b"-----BEGIN CERTIFICATE-----\nMIIBCLI==\n-----END CERTIFICATE-----\n";
const KEY_PEM: &[u8] = b"-----BEGIN PRIVATE KEY-----\nMIIEKEY==\n-----END PRIVATE KEY-----\n";

fn sample_p12(fill: u8) -> Vec<u8> {
    let mut b = vec![0x30, 0x12, 0x02, 0x01, 0x03, 0x30, 0x0d];
    b.extend_from_slice(&[fill; 13]);
    b
}

fn raw_http(addr: SocketAddr, req: &[u8]) -> (u16, String, Vec<u8>) {
    common::raw_http_exchange_bytes(addr, req, Duration::from_secs(3), false)
}

fn post_json(addr: SocketAddr, path: &str, body: &str) -> (u16, Vec<u8>) {
    let (st, _, resp) = raw_http(
        addr,
        format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    (st, resp)
}

#[test]
fn p1_1_and_p2_1_unconditional_8021x_secret_redaction_and_privacy_scrubber_hardening() {
    // P1-1: 802.1X secrets must be scrubbed unconditionally EVEN when privacy toggle is OFF.
    let secret_log = b"eap=PEAP password=\"CorpSecret1\" passwd=RawPass2\n\
        eap=TLS private_key_passwd=\"KeySecret3\" \"key_passphrase\": \"P12Secret4\"\n\
        {\"private_key_b64\":\"QUJDREVGRw==\",\"client_pkcs12_b64\":\"MIIBP12RAW==\"}\n";
    for enabled in [false, true] {
        let out = String::from_utf8(scrub_public_log_bytes(
            secret_log,
            &PrivacyScrubConfig {
                enabled,
                known_ssids: Vec::new(),
                mac_hash_salt: "salt".to_string(),
            },
        ))
        .unwrap();
        for leak in [
            "CorpSecret1",
            "RawPass2",
            "KeySecret3",
            "P12Secret4",
            "QUJDREVGRw==",
            "MIIBP12RAW==",
        ] {
            assert!(
                !out.contains(leak),
                "802.1X secret {leak:?} leaked (enabled={enabled}): {out}"
            );
        }
    }

    // P2-1: Short ASCII known_ssids ("at", "lat", "vin") must NOT defeat GPS/VIN KV scrubbing
    // or corrupt keywords like `status`; multi-constellation NMEA & multi-word iPhone names scrub.
    let pii_log = b"$GLGGA,123519,5545.123,N,03737.456,E,1,08,0.9,150.0,M,,*11 $GAZDA,123519,29,12,2026,00,00*55 $GBGSA,A,3,01,02*22\n\
        status=ok lat=37.774929 lon=-122.419416 vin=JM1BM1V75G1234567 connected to at on wlan0\n\
        peer Alex Harding's iPhone rejoined; also James\xe2\x80\x99 iPad and bob's iphone\n";
    let scrubbed = String::from_utf8(scrub_public_log_bytes(
        pii_log,
        &PrivacyScrubConfig {
            enabled: true,
            known_ssids: vec!["at".to_string(), "lat".to_string(), "vin".to_string()],
            mac_hash_salt: "salt".to_string(),
        },
    ))
    .unwrap();
    for leak in [
        "5545.123",
        "2026,00,00",
        "01,02",
        "37.774929",
        "-122.419416",
        "JM1BM1V75G1234567",
        "Alex",
        "Harding",
        "James",
        "bob's",
    ] {
        assert!(!scrubbed.contains(leak), "PII {leak:?} leaked: {scrubbed}");
    }
    // Keyword `status=ok` preserved; standalone SSID `at` scrubbed cleanly.
    assert!(scrubbed.contains("status=ok"), "corrupted log: {scrubbed}");
    assert!(scrubbed.contains("connected to <ssid-redacted> on wlan0"));

    // Non-ASCII UTF-8 bytes between `$` and `,` at offset +6 must NEVER panic on char boundaries!
    let utf8_dollar = b"$a\xe2\x80\x99b,foo $\xf0\x9f\x8d\x82x,bar\n";
    let utf8_out = String::from_utf8(scrub_public_log_bytes(
        utf8_dollar,
        &PrivacyScrubConfig {
            enabled: true,
            known_ssids: Vec::new(),
            mac_hash_salt: "salt".to_string(),
        },
    ))
    .unwrap();
    assert_eq!(utf8_out, "$a\u{2019}b,foo $\u{1f342}x,bar\n");
}

#[test]
fn p1_2_legacy_single_slot_wifi_edits_and_deletes_cleanly_in_companion_api() {
    let td = TempDir::new("legacy-slot");
    let state_dir = td.path().join("state");
    let legacy_cfg: DevSyncConfig =
        serde_json::from_str(r#"{"wifi_ssid":"OldGarage","wifi_psk":"LegacySecret123"}"#).unwrap();
    legacy_cfg.save_to_dir(&state_dir).unwrap();

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            initial_config: legacy_cfg,
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // 1. GET /api/state exposes legacy slot with ID `"slot-1"` (matching migrate_legacy_wifi)
    let (st_get, _, body_get) = raw_http(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_get, 200);
    let st_json: serde_json::Value = serde_json::from_slice(&body_get).unwrap();
    assert_eq!(st_json["networks"].as_array().unwrap().len(), 1);
    let slot_id = st_json["networks"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(slot_id, "slot-1");

    // 2. Edit legacy slot with blank PSK (changing mode) preserves PSK and does NOT duplicate slot!
    let edit_body = serde_json::json!({
        "id": slot_id,
        "ssid": "OldGarage",
        "mode": "on_demand_only",
        "auth_type": "wpa_psk",
        "psk": null
    })
    .to_string();
    let (st_edit, resp_edit) = post_json(addr, "/api/networks", &edit_body);
    assert_eq!(st_edit, 200);
    let edit_json: serde_json::Value = serde_json::from_slice(&resp_edit).unwrap();
    assert_eq!(edit_json["networks"].as_array().unwrap().len(), 1);
    assert_eq!(edit_json["networks"][0]["mode"], "on_demand_only");

    // 3. DELETE /api/networks/<id> succeeds with 200 and removes the slot cleanly!
    let (st_del, _, resp_del) = raw_http(
        addr,
        format!("DELETE /api/networks/{slot_id} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_del, 200);
    let del_json: serde_json::Value = serde_json::from_slice(&resp_del).unwrap();
    assert!(del_json["networks"].as_array().unwrap().is_empty());

    srv.shutdown();
}

#[test]
fn p1_3_atomic_cert_update_delete_and_forget_preserve_live_certs_when_config_save_fails() {
    let td = TempDir::new("atomic-certs");
    let state_dir = td.path().join("state");

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // Create initial EAP-PEAP slot with CA_PEM_A
    let init_body = serde_json::json!({
        "id": "slot-1",
        "ssid": "CorpNet",
        "mode": "auto_on_park",
        "auth_type": "eap_peap",
        "identity": "alice",
        "password": "InitPassword123",
        "ca_cert_b64": base64_encode(CA_PEM_A)
    })
    .to_string();
    assert_eq!(post_json(addr, "/api/networks", &init_body).0, 200);
    let live_ca = wifi_certs_dir(&state_dir).join("slot_slot-1_ca.pem");
    assert_eq!(fs::read(&live_ca).unwrap(), CA_PEM_A);

    // Force `save_to_dir` to fail deterministically (even as root in Docker!) by replacing
    // `dev-sync.json` with a directory -> rename(file, dir) fails with EISDIR!
    let cfg_path = state_dir.join("dev-sync.json");
    let saved_cfg_bytes = fs::read(&cfg_path).unwrap();
    fs::remove_file(&cfg_path).unwrap();
    fs::create_dir(&cfg_path).unwrap();

    // 1. Update with CA_PEM_B fails 500 -> live CA_PEM_A untouched AND no orphan generation files!
    let upd_body = serde_json::json!({
        "id": "slot-1",
        "ssid": "CorpNet",
        "mode": "auto_on_park",
        "auth_type": "eap_peap",
        "identity": "alice",
        "ca_cert_b64": base64_encode(CA_PEM_B)
    })
    .to_string();
    assert_eq!(post_json(addr, "/api/networks", &upd_body).0, 500);
    assert_eq!(fs::read(&live_ca).unwrap(), CA_PEM_A);
    let cert_files: Vec<_> = fs::read_dir(wifi_certs_dir(&state_dir))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(cert_files.len(), 1, "orphan cert left after failed update");

    // 2. DELETE fails 500 -> live CA_PEM_A is STILL preserved on disk!
    let (st_del_fail, _, _) = raw_http(
        addr,
        format!("DELETE /api/networks/slot-1 HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_del_fail, 500);
    assert_eq!(fs::read(&live_ca).unwrap(), CA_PEM_A);

    // 3. `forget_wifi_in_dir` fails -> live CA_PEM_A & in-memory slots preserved!
    let mut cfg: DevSyncConfig = serde_json::from_slice(&saved_cfg_bytes).unwrap();
    assert!(cfg.forget_wifi_in_dir(&state_dir).is_err());
    assert_eq!(cfg.saved_networks.len(), 1);
    assert_eq!(fs::read(&live_ca).unwrap(), CA_PEM_A);

    // Restore `dev-sync.json` file; update with CA_PEM_B now succeeds and prunes old CA_PEM_A!
    fs::remove_dir(&cfg_path).unwrap();
    fs::write(&cfg_path, &saved_cfg_bytes).unwrap();
    assert_eq!(post_json(addr, "/api/networks", &upd_body).0, 200);
    let after_files: Vec<PathBuf> = fs::read_dir(wifi_certs_dir(&state_dir))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(after_files.len(), 1);
    assert_eq!(fs::read(&after_files[0]).unwrap(), CA_PEM_B);

    srv.shutdown();
}

#[test]
fn p1_4_eap_tls_p12_pem_transitions_and_unencrypted_passphrase_rotation() {
    let td = TempDir::new("p12-pem-rot");
    let state_dir = td.path().join("state");

    // Direct config validation rejects .p12 combined with separate private_key_path!
    let p12 =
        store_wifi_cert(&state_dir, "v1", WifiCertKind::ClientPkcs12, &sample_p12(1)).unwrap();
    let key = store_wifi_cert(&state_dir, "v1", WifiCertKind::PrivateKeyPem, KEY_PEM).unwrap();
    let bad_mix = SavedWifiNetwork {
        id: "v1".to_string(),
        ssid: "BadMix".to_string(),
        mode: WifiConnectMode::AutoOnPark,
        auth: WifiAuth::EapTls {
            identity: "car@example.org".to_string(),
            ca_cert_path: None,
            client_cert_path: p12,
            private_key_path: Some(key),
            key_passphrase: None,
            domain_suffix_match: None,
        },
    };
    assert!(bad_mix.validate().is_err());

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // 1. Create encrypted .p12 slot
    let add_p12 = serde_json::json!({
        "id": "slot-1",
        "ssid": "Enterprise",
        "mode": "auto_on_park",
        "auth_type": "eap_tls",
        "identity": "car@example.org",
        "client_pkcs12_b64": base64_encode(&sample_p12(0xaa)),
        "key_passphrase": "OldEncryptedPass"
    })
    .to_string();
    let (st1, resp1) = post_json(addr, "/api/networks", &add_p12);
    assert_eq!(st1, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&resp1).unwrap()["networks"][0]["has_key_passphrase"],
        true
    );

    // 2. Uploading ONLY private_key on an existing .p12 slot fails closed (400)!
    let bad_key_only = serde_json::json!({
        "id": "slot-1",
        "ssid": "Enterprise",
        "mode": "auto_on_park",
        "auth_type": "eap_tls",
        "identity": "car@example.org",
        "private_key_b64": base64_encode(KEY_PEM)
    })
    .to_string();
    assert_eq!(post_json(addr, "/api/networks", &bad_key_only).0, 400);

    // 3. Rotating to a brand-new UNENCRYPTED .p12 (blank key_passphrase) clears key_passphrase!
    let unenc_p12 = serde_json::json!({
        "id": "slot-1",
        "ssid": "Enterprise",
        "mode": "auto_on_park",
        "auth_type": "eap_tls",
        "identity": "car@example.org",
        "client_pkcs12_b64": base64_encode(&sample_p12(0xbb)),
        "key_passphrase": null
    })
    .to_string();
    let (st3, resp3) = post_json(addr, "/api/networks", &unenc_p12);
    assert_eq!(st3, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&resp3).unwrap()["networks"][0]["has_key_passphrase"],
        false
    );

    // 4. Transitioning from .p12 to PEM client_cert + private_key succeeds and prunes old .p12!
    let to_pem = serde_json::json!({
        "id": "slot-1",
        "ssid": "Enterprise",
        "mode": "auto_on_park",
        "auth_type": "eap_tls",
        "identity": "car@example.org",
        "client_cert_b64": base64_encode(CLIENT_PEM),
        "private_key_b64": base64_encode(KEY_PEM)
    })
    .to_string();
    assert_eq!(post_json(addr, "/api/networks", &to_pem).0, 200);
    let names: Vec<String> = fs::read_dir(wifi_certs_dir(&state_dir))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("slot_slot-1") && n.ends_with(".p12"))
    );
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("slot_slot-1") && n.ends_with("client.pem"))
    );
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("slot_slot-1") && n.ends_with("key.pem"))
    );
    // Unrelated slot `v1` cert remains untouched!
    assert!(names.iter().any(|n| n == "slot_v1_client.p12"));

    srv.shutdown();
}

#[test]
fn p2_2_same_origin_host_origin_content_type_and_header_cap_hardening() {
    let td = TempDir::new("origin-hard");
    let state_dir = td.path().join("state");

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            state_dir: Some(state_dir),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // 1. Oversized HTTP headers (> 16 KiB) rejected with 431!
    let big_hdr = "X-Pad: ".to_string() + &"A".repeat(17 * 1024);
    let (st_431, _, _) = raw_http(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\n{big_hdr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_431, 431);

    // 2. DNS-rebinding Host headers & missing Host rejected with 403!
    for bad_req in [
        "GET / HTTP/1.1\r\n\r\n".to_string(),
        "GET / HTTP/1.1\r\nHost: evil.com\r\n\r\n".to_string(),
        "GET /api/state HTTP/1.1\r\nHost: 192.168.100.1.evil.com\r\n\r\n".to_string(),
        format!(
            "GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            addr.port().wrapping_add(1)
        ),
    ] {
        let (st, _, _) = raw_http(addr, bad_req.as_bytes());
        assert_eq!(st, 403, "expected 403 for {bad_req:?}");
    }

    // 3. Cross-origin web tab Origins & Sec-Fetch-Site rejected with 403!
    for bad_origin in [
        "https://evil.com",
        "http://evil.com",
        "null",
        "http://127.0.0.1",
        "http://192.168.100.1.evil.com",
        "https://192.168.100.1",
    ] {
        let (st, _, _) = raw_http(
            addr,
            format!(
                "POST /api/logs/relay-meta HTTP/1.1\r\nHost: {addr}\r\nOrigin: {bad_origin}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
            )
            .as_bytes(),
        );
        assert_eq!(st, 403, "expected 403 for Origin={bad_origin:?}");
    }
    let (st_sfs, _, _) = raw_http(
        addr,
        format!(
            "POST /api/logs/relay-meta HTTP/1.1\r\nHost: {addr}\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        )
        .as_bytes(),
    );
    assert_eq!(st_sfs, 403);

    // 4. Non-JSON Content-Type (CORS-simple form/multipart/text/missing) rejected with 415 on ALL mutating /api/* routes!
    for bad_ct_req in [
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: {addr}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}"
        ),
        format!(
            "POST /api/networks HTTP/1.1\r\nHost: {addr}\r\nContent-Type: multipart/form-data; boundary=B\r\nContent-Length: 5\r\n\r\n--B--"
        ),
        format!(
            "POST /api/settings HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 3\r\n\r\na=1"
        ),
        format!("POST /api/logs/relay-meta HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\n\r\n"),
        format!(
            "POST /api/logs/relay-complete HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\n\r\n"
        ),
        format!("DELETE /api/networks/slot-1 HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
    ] {
        let (st, _, _) = raw_http(addr, bad_ct_req.as_bytes());
        assert_eq!(st, 415, "expected 415 for {bad_ct_req:?}");
    }

    // 5. Same-origin Origin & Sec-Fetch-Site=same-origin with application/json; charset=utf-8 SUCCEED!
    let (st_ok, _, _) = raw_http(
        addr,
        format!(
            "POST /api/settings HTTP/1.1\r\nHost: localhost:{}\r\nOrigin: http://localhost:{}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: 2\r\n\r\n{{}}",
            addr.port(),
            addr.port()
        )
        .as_bytes(),
    );
    assert_eq!(st_ok, 200);

    srv.shutdown();
}

#[test]
fn oversized_unterminated_header_stream_rejects_431_without_buffering_past_cap() {
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // Send > 16 KiB of header bytes WITH NO `\r\n\r\n` terminator and keep the socket open.
    // The server must reject immediately at the 16 KiB pre-parse cap with 431 instead of
    // buffering unboundedly or waiting for a terminator / timeout.
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut payload = format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\nX-Pad: ").into_bytes();
    payload.resize(payload.len() + 17 * 1024, b'A');
    s.write_all(&payload).unwrap();
    s.flush().unwrap();

    let t0 = Instant::now();
    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    let resp_str = String::from_utf8_lossy(&resp);
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "431 rejection waited for timeout instead of rejecting at 16 KiB cap: {:?}",
        t0.elapsed()
    );
    assert!(
        resp_str.starts_with("HTTP/1.1 431"),
        "expected 431 Request Header Fields Too Large, got {resp_str:?}"
    );
    assert!(
        resp_str.to_ascii_lowercase().contains("connection: close"),
        "expected Connection: close on 431 response, got {resp_str:?}"
    );

    let t_shut = Instant::now();
    srv.shutdown();
    assert!(t_shut.elapsed() < Duration::from_millis(500));
    drop(s);
}

#[test]
fn bounded_worker_pool_returns_503_on_flood_and_shuts_down_promptly() {
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: None,
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // Hold all 8 worker slots busy with partial-header connections.
    let mut holders = Vec::new();
    for _ in 0..8 {
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        s.write_all(b"GET /api/state HTTP/1.1\r\n").unwrap();
        s.flush().unwrap();
        holders.push(s);
    }
    std::thread::sleep(Duration::from_millis(60));

    // 9th concurrent connection must be rejected immediately with 503 Service Busy (no thread leak).
    let (st_503, head_503, _) = raw_http(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_503, 503);
    assert!(head_503.to_ascii_lowercase().contains("connection: close"));

    let t_shut = Instant::now();
    srv.shutdown();
    assert!(
        t_shut.elapsed() < Duration::from_millis(500),
        "shutdown stalled with 8 active partial-header workers: {:?}",
        t_shut.elapsed()
    );
    drop(holders);
}
