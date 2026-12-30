// SPDX-License-Identifier: GPL-3.0-or-later
//! Targeted security, atomicity, privacy, and HTTP/multipart framing regression tests for the
//! Zero-USB Kodo Companion sync engine.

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
use std::time::Duration;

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
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(req).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    match stream.read_to_end(&mut raw) {
        Ok(_) => {}
        Err(e) if !raw.is_empty() && e.kind() == std::io::ErrorKind::ConnectionReset => {}
        Err(e) => panic!("unexpected HTTP read error: {e}"),
    }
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

fn auth_session(srv: &SetupServerHandle) -> (String, String) {
    let addr = srv.bind_addr();
    let tok = srv.token();
    let (st, head, _) = raw_http(
        addr,
        format!("GET /{tok} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
    );
    assert_eq!(st, 302);
    let cookie = head
        .lines()
        .find(|l| l.starts_with("Set-Cookie: gl_session="))
        .unwrap()
        .strip_prefix("Set-Cookie: ")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let (_, _, body) = raw_http(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n").as_bytes(),
    );
    let csrf = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();
    (cookie, csrf)
}

fn post_json(addr: SocketAddr, path: &str, cookie: &str, csrf: &str, body: &str) -> (u16, Vec<u8>) {
    let (st, _, resp) = raw_http(
        addr,
        format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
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
            timeout: Duration::from_secs(30),
            initial_config: legacy_cfg,
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let (cookie, csrf) = auth_session(&srv);

    // 1. GET /api/state exposes legacy slot with ID `"slot-1"` (matching migrate_legacy_wifi)
    let (st_get, _, body_get) = raw_http(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n").as_bytes(),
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
    let (st_edit, resp_edit) = post_json(addr, "/api/networks", &cookie, &csrf, &edit_body);
    assert_eq!(st_edit, 200);
    let edit_json: serde_json::Value = serde_json::from_slice(&resp_edit).unwrap();
    assert_eq!(edit_json["networks"].as_array().unwrap().len(), 1);
    assert_eq!(edit_json["networks"][0]["mode"], "on_demand_only");

    // 3. DELETE /api/networks/<id> succeeds with 200 and removes the slot cleanly!
    let (st_del, _, resp_del) = raw_http(
        addr,
        format!("DELETE /api/networks/{slot_id} HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\n\r\n")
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
            timeout: Duration::from_secs(30),
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let (cookie, csrf) = auth_session(&srv);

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
    assert_eq!(
        post_json(addr, "/api/networks", &cookie, &csrf, &init_body).0,
        200
    );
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
    assert_eq!(
        post_json(addr, "/api/networks", &cookie, &csrf, &upd_body).0,
        500
    );
    assert_eq!(fs::read(&live_ca).unwrap(), CA_PEM_A);
    let cert_files: Vec<_> = fs::read_dir(wifi_certs_dir(&state_dir))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(cert_files.len(), 1, "orphan cert left after failed update");

    // 2. DELETE fails 500 -> live CA_PEM_A is STILL preserved on disk!
    let (st_del_fail, _, _) = raw_http(
        addr,
        format!("DELETE /api/networks/slot-1 HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_del_fail, 500);
    assert_eq!(fs::read(&live_ca).unwrap(), CA_PEM_A);

    // 3. `forget_wifi_and_ssh_in_dir` fails -> live CA_PEM_A & in-memory slots preserved!
    let mut cfg: DevSyncConfig = serde_json::from_slice(&saved_cfg_bytes).unwrap();
    assert!(cfg.forget_wifi_and_ssh_in_dir(&state_dir).is_err());
    assert_eq!(cfg.saved_networks.len(), 1);
    assert_eq!(fs::read(&live_ca).unwrap(), CA_PEM_A);

    // Restore `dev-sync.json` file; update with CA_PEM_B now succeeds and prunes old CA_PEM_A!
    fs::remove_dir(&cfg_path).unwrap();
    fs::write(&cfg_path, &saved_cfg_bytes).unwrap();
    assert_eq!(
        post_json(addr, "/api/networks", &cookie, &csrf, &upd_body).0,
        200
    );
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
            timeout: Duration::from_secs(30),
            state_dir: Some(state_dir.clone()),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let (cookie, csrf) = auth_session(&srv);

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
    let (st1, resp1) = post_json(addr, "/api/networks", &cookie, &csrf, &add_p12);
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
    assert_eq!(
        post_json(addr, "/api/networks", &cookie, &csrf, &bad_key_only).0,
        400
    );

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
    let (st3, resp3) = post_json(addr, "/api/networks", &cookie, &csrf, &unenc_p12);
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
    assert_eq!(
        post_json(addr, "/api/networks", &cookie, &csrf, &to_pem).0,
        200
    );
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
fn p2_2_strict_multipart_framing_spoof_resistance_and_header_cap() {
    let td = TempDir::new("mp-hard");
    let state_dir = td.path().join("state");

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            timeout: Duration::from_secs(30),
            state_dir: Some(state_dir),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let (cookie, csrf) = auth_session(&srv);

    // 1. Oversized HTTP headers (> 16 KiB) rejected with 431!
    let big_hdr = "X-Pad: ".to_string() + &"A".repeat(17 * 1024);
    let (st_431, _, _) = raw_http(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: x\r\n{big_hdr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_431, 431);

    // 2. Truncated multipart missing closing `--BOUND--` fails closed with 400!
    let trunc = b"--GLB\r\nContent-Disposition: form-data; name=\"ssid\"\r\n\r\nTest\r\n--GLB\r\n";
    let (st_trunc, _, _) = raw_http(
        addr,
        [
            format!(
                "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: multipart/form-data; Boundary=\"GLB\"\r\nContent-Length: {}\r\n\r\n",
                trunc.len()
            )
            .into_bytes(),
            trunc.to_vec(),
        ]
        .concat()
        .as_slice(),
    );
    assert_eq!(st_trunc, 400);

    // 3. Quoted `filename="x;name=psk"; name="ca_cert"` is NOT spoofed, and mixed-case `Boundary=` works!
    let mut good = Vec::new();
    let mut push_part = |disp: &str, val: &[u8]| {
        good.extend_from_slice(format!("--GLB\r\nContent-Disposition: {disp}\r\n\r\n").as_bytes());
        good.extend_from_slice(val);
        good.extend_from_slice(b"\r\n");
    };
    push_part("form-data; name=\"id\"", b"slot-1");
    push_part("form-data; name=\"ssid\"", b"SpoofSafe");
    push_part("form-data; name=\"auth_type\"", b"eap_peap");
    push_part("form-data; name=\"identity\"", b"bob");
    push_part("form-data; name=\"password\"", b"SafePass123");
    push_part(
        "form-data; filename=\"evil;name=password\"; name=\"ca_cert\"",
        CA_PEM_A,
    );
    good.extend_from_slice(b"--GLB--\r\n");
    let (st_ok, _, resp_ok) = raw_http(
        addr,
        [
            format!(
                "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: multipart/form-data; Boundary=\"GLB\"\r\nContent-Length: {}\r\n\r\n",
                good.len()
            )
            .into_bytes(),
            good,
        ]
        .concat()
        .as_slice(),
    );
    assert_eq!(st_ok, 200);
    let ok_json: serde_json::Value = serde_json::from_slice(&resp_ok).unwrap();
    assert_eq!(ok_json["networks"][0]["has_ca_cert"], true);

    // 4. > 32 multipart parts fails closed with 400 (never silently truncates)!
    let mut too_many = Vec::new();
    for idx in 0..33 {
        too_many.extend_from_slice(
            format!("--GLB\r\nContent-Disposition: form-data; name=\"f{idx}\"\r\n\r\nv\r\n")
                .as_bytes(),
        );
    }
    too_many.extend_from_slice(b"--GLB--\r\n");
    let (st_many, _, _) = raw_http(
        addr,
        [
            format!(
                "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: multipart/form-data; boundary=GLB\r\nContent-Length: {}\r\n\r\n",
                too_many.len()
            )
            .into_bytes(),
            too_many,
        ]
        .concat()
        .as_slice(),
    );
    assert_eq!(st_many, 400);

    // 5. Embedded `--GLB` inside binary `.p12` bytes (without preceding `\r\n`) does NOT split!
    let mut embedded_p12 = vec![0x30, 0x16, 0x02, 0x01, 0x03];
    embedded_p12.extend_from_slice(b"xx--GLBzz");
    embedded_p12.extend_from_slice(&[0xaa; 10]);
    let mut bin_mp = Vec::new();
    for (k, v) in [
        ("id", b"slot-2".as_slice()),
        ("ssid", b"BinSafe".as_slice()),
        ("auth_type", b"eap_tls".as_slice()),
        ("identity", b"car@example.org".as_slice()),
        ("client_pkcs12", embedded_p12.as_slice()),
    ] {
        bin_mp.extend_from_slice(
            format!("--GLB\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n").as_bytes(),
        );
        bin_mp.extend_from_slice(v);
        bin_mp.extend_from_slice(b"\r\n");
    }
    bin_mp.extend_from_slice(b"--GLB--\r\n");
    let (st_bin, _, _) = raw_http(
        addr,
        [
            format!(
                "POST /api/networks HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nX-CSRF-Token: {csrf}\r\nContent-Type: multipart/form-data; boundary=GLB\r\nContent-Length: {}\r\n\r\n",
                bin_mp.len()
            )
            .into_bytes(),
            bin_mp,
        ]
        .concat()
        .as_slice(),
    );
    assert_eq!(st_bin, 200);

    srv.shutdown();
}
