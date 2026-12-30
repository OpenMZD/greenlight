// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for `DevSyncConfig`, OpenSSH key/CA validation, RAM log bundler secret
//! redaction, bounded `p4` away-from-home queue, and pure-Rust HTTP log uploader.

use flate2::read::GzDecoder;
use greenlight_sync::{
    CARPLAY_AP_IP, ConfigError, DevSyncConfig, DiagQueue, DiagQueueConfig, DiagQueueGate,
    Ed25519SigningKey, HttpLogUploader, HttpUploadConfig, LogBundleError, LogBundleSources,
    LogUploader, MockLogUploader, UploadMethod, UploadScheme, UploadUrlPolicy,
    append_authorized_key_in_dir, authorized_keys_path, base64_encode, build_ram_log_bundle,
    cleanup_shutdown_tail_after_upload, config_path, count_authorized_keys_in_dir,
    count_authorized_keys_str, format_openssh_ed25519_public, has_legacy_ssh_keys_in_dir,
    is_resolved_upload_ipv4_allowed, load_pem_root_certs, migrate_legacy_ssh_keys_in_dir,
    redact_log_bytes, sync_drive_logs_on_park, validate_bearer_token,
    validate_ssh_authorized_key_line, validate_upload_url,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

static TMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TMP_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gl-sync-devcfg-{tag}-{}-{id}", std::process::id()));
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

fn sample_ed25519_pubkey(seed_byte: u8, comment: &str) -> String {
    let sk = Ed25519SigningKey::from_seed([seed_byte; 32]);
    format_openssh_ed25519_public(&sk.public_key(), comment)
}

fn sample_ssh_wire_key(key_type: &str, body_len: usize, comment: &str) -> String {
    let mut blob = Vec::new();
    blob.extend_from_slice(&(key_type.len() as u32).to_be_bytes());
    blob.extend_from_slice(key_type.as_bytes());
    blob.extend_from_slice(&(body_len as u32).to_be_bytes());
    blob.resize(blob.len() + body_len, 0x42);
    format!("{key_type} {} {comment}", base64_encode(&blob))
}

fn extract_tar_gz_entries(gz: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut dec = GzDecoder::new(gz);
    let mut tar = Vec::new();
    dec.read_to_end(&mut tar).expect("valid gzip stream");
    let mut out = BTreeMap::new();
    let mut off = 0usize;
    while off + 512 <= tar.len() {
        let hdr = &tar[off..off + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = hdr[0..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = std::str::from_utf8(&hdr[0..name_end]).unwrap();
        let pref_end = hdr[345..500].iter().position(|&b| b == 0).unwrap_or(155);
        let prefix = std::str::from_utf8(&hdr[345..345 + pref_end]).unwrap();
        let full = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let sz_raw = std::str::from_utf8(&hdr[124..136])
            .unwrap()
            .trim_matches(|c: char| c == '\0' || c == ' ');
        let sz = usize::from_str_radix(sz_raw, 8).expect("valid octal size");
        off += 512;
        assert!(off + sz <= tar.len(), "tar entry truncated");
        out.insert(full, tar[off..off + sz].to_vec());
        off += sz.div_ceil(512) * 512;
    }
    out
}

#[test]
fn dev_sync_config_roundtrip_0600_redaction_and_forget() {
    let td = TempDir::new("cfg-rt");
    let state_dir = td.path().join("guest");

    let key1 = sample_ed25519_pubkey(0x21, "dev@laptop");
    let ca1 = format!(
        "cert-authority,principals=\"root,dev-1\" {}",
        sample_ed25519_pubkey(0x22, "ca@lab")
    );

    let mut cfg = DevSyncConfig::default();
    cfg.developer_mode_enabled = true;
    cfg.auto_upload_on_park = true;
    cfg.wifi_ssid = Some("GarageWiFi".to_string());
    cfg.wifi_psk = Some("SuperSecretPassphrase99".to_string());
    cfg.upload_url = Some("http://10.0.0.50:8788/upload".to_string());
    cfg.upload_bearer_token = Some("tok_live_987654321".to_string());

    // Debug MUST redact both wifi_psk and upload_bearer_token.
    let dbg = format!("{cfg:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("SuperSecretPassphrase99"));
    assert!(!dbg.contains("tok_live_987654321"));

    assert_eq!(
        cfg.lan_upload_firewall_target().unwrap(),
        Some((Ipv4Addr::new(10, 0, 0, 50), 8788))
    );

    cfg.save_to_dir(&state_dir).unwrap();
    append_authorized_key_in_dir(&state_dir, &key1).unwrap();
    append_authorized_key_in_dir(&state_dir, &ca1).unwrap();
    // Deduplicating an identical entry keeps count at 2
    assert_eq!(append_authorized_key_in_dir(&state_dir, &key1).unwrap(), 2);
    assert_eq!(count_authorized_keys_in_dir(&state_dir), 2);

    let cfg_file = config_path(&state_dir);
    let ak_file = authorized_keys_path(&state_dir);
    assert_eq!(fs::metadata(&state_dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&cfg_file).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&ak_file).unwrap().mode() & 0o777, 0o600);

    let loaded = DevSyncConfig::load_from_dir(&state_dir).unwrap().unwrap();
    assert_eq!(loaded, cfg);

    // forget_wifi_in_dir scrubs Wi-Fi/upload creds atomically while preserving authorized_keys!
    cfg.forget_wifi_in_dir(&state_dir).unwrap();
    assert!(cfg.wifi_ssid.is_none());
    assert!(cfg.wifi_psk.is_none());
    assert!(cfg.upload_url.is_none());
    assert!(cfg.upload_bearer_token.is_none());
    assert!(cfg.developer_mode_enabled);
    assert!(cfg.auto_upload_on_park);
    assert_eq!(
        count_authorized_keys_in_dir(&state_dir),
        2,
        "Forget Home Wi-Fi must NEVER wipe native authorized_keys"
    );

    let reloaded = DevSyncConfig::load_from_dir(&state_dir).unwrap().unwrap();
    assert_eq!(reloaded, cfg);
    let raw = fs::read_to_string(&cfg_file).unwrap();
    assert!(!raw.contains("SuperSecretPassphrase99"));
    assert!(!raw.contains("tok_live_987654321"));
}

#[test]
fn dev_sync_config_rejects_ssrf_urls_bad_tokens_and_malicious_ssh_keys() {
    // Valid HTTPS + RFC1918 LAN HTTP URLs
    let https = validate_upload_url("https://logs.example.com/v1/upload").unwrap();
    assert_eq!(https.scheme, UploadScheme::Https);
    assert_eq!(https.port, 443);
    assert_eq!(https.lan_firewall_target(), None);

    let https_443 = validate_upload_url("https://logs.example.com:443/upload").unwrap();
    assert_eq!(https_443.to_url_string(), "https://logs.example.com/upload");

    let lan_172 = validate_upload_url("http://172.16.20.5:8788/upload").unwrap();
    assert_eq!(
        lan_172.lan_firewall_target(),
        Some((Ipv4Addr::new(172, 16, 20, 5), 8788))
    );

    let lan_192 = validate_upload_url("http://192.168.50.10:8788/upload").unwrap();
    assert_eq!(
        lan_192.lan_firewall_target(),
        Some((Ipv4Addr::new(192, 168, 50, 10), 8788))
    );

    // Reject SSRF, non-HTTP schemes, control chars, userinfo, plaintext DNS/public IP, CarPlay AP
    for bad in [
        "",
        "file:///etc/passwd",
        "ftp://10.0.0.50:21/upload",
        "http://127.0.0.1:8788/upload",
        "http://192.168.100.1:8790/save",
        "http://169.254.169.254:80/latest/meta-data",
        "http://8.8.8.8:80/upload",
        "http://logs.example.com:8788/upload",
        "http://10.0.0.50/upload",
        "http://10.0.0.50:0/upload",
        "https://localhost/upload",
        "https://127.0.0.1/upload",
        "https://127.1/upload",
        "https://0177.0.0.1/upload",
        "https://0x7f.0.0.1/upload",
        "https://0x7f.0x0.0x0.0x1/upload",
        "https://192.168.25601/upload",
        "https://169.254.43518/upload",
        "https://2130706433/upload",
        "https://169.254.169.254/upload",
        "https://192.168.100.1/upload",
        "https://logs.example.com:8443/upload",
        "https://user:pass@logs.example.com/upload",
        "https://logs.example.com/up\r\nload",
        "https://logs.example.com/../etc",
        "https://[::1]/upload",
    ] {
        assert!(
            validate_upload_url(bad).is_err(),
            "expected URL to be rejected: {bad:?}"
        );
    }

    // DNS-rebinding resolved IPv4 SSRF guard matrix
    assert!(!is_resolved_upload_ipv4_allowed(
        Ipv4Addr::LOCALHOST,
        true,
        UploadUrlPolicy::Strict
    ));
    assert!(!is_resolved_upload_ipv4_allowed(
        Ipv4Addr::new(169, 254, 169, 254),
        true,
        UploadUrlPolicy::Strict
    ));
    assert!(!is_resolved_upload_ipv4_allowed(
        CARPLAY_AP_IP,
        true,
        UploadUrlPolicy::Strict
    ));
    assert!(!is_resolved_upload_ipv4_allowed(
        Ipv4Addr::new(100, 64, 0, 1),
        true,
        UploadUrlPolicy::Strict
    ));
    assert!(is_resolved_upload_ipv4_allowed(
        Ipv4Addr::new(93, 184, 216, 34),
        true,
        UploadUrlPolicy::Strict
    ));
    assert!(is_resolved_upload_ipv4_allowed(
        Ipv4Addr::new(10, 0, 0, 50),
        false,
        UploadUrlPolicy::Strict
    ));
    assert!(!is_resolved_upload_ipv4_allowed(
        CARPLAY_AP_IP,
        false,
        UploadUrlPolicy::Strict
    ));
    assert!(!is_resolved_upload_ipv4_allowed(
        Ipv4Addr::LOCALHOST,
        false,
        UploadUrlPolicy::Strict
    ));
    assert!(is_resolved_upload_ipv4_allowed(
        Ipv4Addr::LOCALHOST,
        false,
        UploadUrlPolicy::AllowLoopbackForTests
    ));

    // Bearer token hygiene
    assert!(validate_bearer_token("gl_tok_abc123.XYZ-_").is_ok());
    assert!(validate_bearer_token("").is_err());
    assert!(validate_bearer_token("has space").is_err());
    assert!(validate_bearer_token("bad\r\nX-Injected: 1").is_err());
}

#[test]
fn dev_sync_config_validates_openssh_keys_ca_and_symlink_guards() {
    // Valid OpenSSH keys & CA lines
    let ed = sample_ed25519_pubkey(0x31, "user@host");
    let ecdsa = sample_ssh_wire_key("ecdsa-sha2-nistp256", 65, "nist@host");
    let rsa = sample_ssh_wire_key("ssh-rsa", 256, "rsa@host");
    assert!(validate_ssh_authorized_key_line(&ed).is_ok());
    assert!(validate_ssh_authorized_key_line(&ecdsa).is_ok());
    assert!(validate_ssh_authorized_key_line(&rsa).is_ok());
    assert!(validate_ssh_authorized_key_line(&format!("cert-authority {ed}")).is_ok());
    assert!(
        validate_ssh_authorized_key_line(&format!("cert-authority,principals=\"root,ops\" {ed}"))
            .is_ok()
    );
    assert!(
        validate_ssh_authorized_key_line(&format!("principals=\"root\",cert-authority {ed}"))
            .is_ok()
    );

    // Native authorized_keys line counter ignores blank lines, comments, and 1-token noise while
    // counting arbitrary manual OpenSSH entries (custom options, custom principals, comments).
    let manual_ak = format!(
        "# Header comment\n\n   # indented comment\n{ed}\ncert-authority,principals=\"alex,root\" {ecdsa}\nrestrict,from=\"10.0.0.0/8\" {rsa}\nstrayword\n"
    );
    assert_eq!(count_authorized_keys_str(&manual_ak), 3);

    // Reject malicious / malformed modal-appended SSH key lines
    let bad_keys = [
        format!("command=\"/bin/sh\" {ed}"),
        format!("cert-authority,command=\"/bin/sh\" {ed}"),
        format!("environment=\"LD_PRELOAD=/tmp/x\" {ed}"),
        format!("principals=\"root\" {ed}"),
        format!("cert-authority,principals=\"\" {ed}"),
        format!("cert-authority,principals=\"root;id\" {ed}"),
        format!("{ed}\n{ed}"),
        format!("{ed} `whoami`"),
        format!("{ed} $(id)"),
        "ssh-ed25519 not-valid-base64!!!".to_string(),
        // Type mismatch: ssh-ed25519 prefix with ssh-rsa wire blob
        format!("ssh-ed25519 {}", rsa.split(' ').nth(1).unwrap()),
        "ssh-dss AAAAB3NzaC1kc3MAAACB".to_string(),
    ];
    for bad in &bad_keys {
        assert!(
            validate_ssh_authorized_key_line(bad).is_err(),
            "expected authorized_keys line rejected: {bad:?}"
        );
    }

    // One-time transparent legacy migration from dev-sync.json -> native 0600 authorized_keys
    let td_mig = TempDir::new("cfg-mig");
    let ca_key = sample_ed25519_pubkey(0x32, "ca@lab");
    let ca_parts: Vec<&str> = ca_key.split_whitespace().collect();
    let legacy_json = serde_json::json!({
        "developer_mode_enabled": true,
        "ssh_authorized_keys": [ed],
        "ssh_trusted_user_ca_keys": [ca_key],
    });
    fs::write(
        config_path(td_mig.path()),
        serde_json::to_string_pretty(&legacy_json).unwrap(),
    )
    .unwrap();
    // Existing DevSyncConfig::load_from_dir still deserializes legacy JSON cleanly!
    assert!(
        DevSyncConfig::load_from_dir(td_mig.path())
            .unwrap()
            .unwrap()
            .developer_mode_enabled
    );
    assert!(has_legacy_ssh_keys_in_dir(td_mig.path()));
    assert_eq!(migrate_legacy_ssh_keys_in_dir(td_mig.path()).unwrap(), 2);
    assert!(!has_legacy_ssh_keys_in_dir(td_mig.path()));
    assert_eq!(count_authorized_keys_in_dir(td_mig.path()), 2);
    let ak_raw = fs::read_to_string(authorized_keys_path(td_mig.path())).unwrap();
    assert!(ak_raw.contains(&ed));
    assert!(ak_raw.contains(&format!(
        "cert-authority,principals=\"root\" {} {}",
        ca_parts[0], ca_parts[1]
    )));
    // Second run is a 0-write no-op; manually deleting a line from authorized_keys stays deleted!
    fs::write(authorized_keys_path(td_mig.path()), format!("{ed}\n")).unwrap();
    assert_eq!(migrate_legacy_ssh_keys_in_dir(td_mig.path()).unwrap(), 0);
    assert_eq!(count_authorized_keys_in_dir(td_mig.path()), 1);

    // Half-configured Wi-Fi fails closed
    let mut half = DevSyncConfig::default();
    half.wifi_ssid = Some("OnlySsid".to_string());
    assert!(matches!(half.validate(), Err(ConfigError::InvalidWifi(_))));

    // Symlink at dev-sync.json or authorized_keys fails closed
    let td = TempDir::new("cfg-sym");
    let target = td.path().join("other.json");
    fs::write(&target, "{}").unwrap();
    symlink(&target, config_path(td.path())).unwrap();
    assert!(DevSyncConfig::load_from_dir(td.path()).is_err());
    symlink(&target, authorized_keys_path(td.path())).unwrap();
    assert_eq!(count_authorized_keys_in_dir(td.path()), 0);
    assert!(append_authorized_key_in_dir(td.path(), &ed).is_err());
}

#[test]
fn ram_log_bundler_redacts_secrets_enforces_allowlist_and_compressed_cap() {
    let td = TempDir::new("bundler");
    let tmp_dir = td.path().join("tmp");
    let guest_dir = td.path().join("guest-logs");
    let tail_dir = td.path().join("p3-persist/diag-tail/last-shutdown");
    fs::create_dir_all(&tmp_dir).unwrap();
    fs::create_dir_all(&guest_dir).unwrap();
    fs::create_dir_all(&tail_dir).unwrap();

    // Allowlisted logs with embedded secrets that MUST be scrubbed
    fs::write(
        tmp_dir.join("mzd-guest.log"),
        "boot ok\n\
         config wifi_psk=\"HomeSecretPass123\" ssid=Garage\n\
         {\"wifi_psk\": \"JsonSecretPass99\", \"upload_bearer_token\": \"gl_secret_tok_777\"}\n\
         Authorization: Bearer eyJhbGciOiJub25lIn0.secretpayload\n\
         retry with Bearer inline_bearer_secret_42 done\n",
    )
    .unwrap();
    fs::write(
        tmp_dir.join("bluetoothd.log"),
        "adapter hci0 ready\nKey=0123456789ABCDEF0123456789ABCDEF\n",
    )
    .unwrap();
    fs::write(
        tmp_dir.join("mzdd.log"),
        "vip_ready ok\n-----BEGIN OPENSSH PRIVATE KEY-----\nSENSITIVE_KEY_MATERIAL_LINE\n-----END OPENSSH PRIVATE KEY-----\nafter_key_line\n",
    )
    .unwrap();
    fs::write(tmp_dir.join("crash-vpu-001.txt"), "SIGSEGV frame=42\n").unwrap();
    // Full MZD_DRIVE_DIAG USB parity extra files
    for extra in [
        "telemetry.jsonl",
        "wifi-1hz.jsonl",
        "drive-diag-adv7180.log",
        "drive-diag-heavy-cam.txt",
        "drive-diag-heavy-hw.txt",
        "drive-diag-wlcore-post90.txt",
    ] {
        fs::write(tmp_dir.join(extra), format!("sample {extra} ok\n")).unwrap();
    }
    fs::write(guest_dir.join("ui-perf.log"), "frame_p99=16.6ms\n").unwrap();
    fs::write(tail_dir.join("meta.txt"), "acc_off_clean=1\n").unwrap();
    fs::write(tail_dir.join("mzdd-flight-recorder.txt"), "ring_tail=ok\n").unwrap();

    // Forbidden / non-allowlisted / symlink files that MUST NEVER enter the archive
    fs::write(tmp_dir.join("sta-wpa.conf"), "psk=\"MustNeverBundle\"\n").unwrap();
    fs::write(tmp_dir.join("unlisted.log"), "unlisted_data\n").unwrap();
    fs::write(guest_dir.join("dev-sync.json"), "{\"wifi_psk\":\"nope\"}\n").unwrap();
    fs::write(guest_dir.join("secret_token.txt"), "nope\n").unwrap();
    let secret_outside = td.path().join("outside-secret.txt");
    fs::write(&secret_outside, "OUTSIDE_SYMLINK_SECRET\n").unwrap();
    symlink(&secret_outside, tmp_dir.join("init.log")).unwrap();
    symlink(&secret_outside, tail_dir.join("dmesg.txt")).unwrap();

    let sources = LogBundleSources {
        tmp_dir,
        guest_logs_dir: guest_dir,
        shutdown_tail_dir: tail_dir,
        run_live_commands: false,
        ..LogBundleSources::default()
    };

    let bundle = build_ram_log_bundle(&sources).unwrap();
    assert!(bundle.filename.ends_with(".tar.gz"));
    assert!(bundle.gz_bytes.len() <= sources.max_compressed_bytes);

    let entries = extract_tar_gz_entries(&bundle.gz_bytes);
    for expected in [
        "meta.json",
        "logs/mzd-guest.log",
        "logs/bluetoothd.log",
        "logs/mzdd.log",
        "logs/crash-vpu-001.txt",
        "logs/telemetry.jsonl",
        "logs/wifi-1hz.jsonl",
        "logs/drive-diag-adv7180.log",
        "logs/drive-diag-heavy-cam.txt",
        "logs/drive-diag-heavy-hw.txt",
        "logs/drive-diag-wlcore-post90.txt",
        "logs/guest/ui-perf.log",
        "prev-shutdown/meta.txt",
        "prev-shutdown/mzdd-flight-recorder.txt",
    ] {
        assert!(entries.contains_key(expected), "missing {expected}");
    }
    for forbidden in [
        "logs/sta-wpa.conf",
        "logs/unlisted.log",
        "logs/init.log",
        "logs/guest/dev-sync.json",
        "logs/guest/secret_token.txt",
        "prev-shutdown/dmesg.txt",
    ] {
        assert!(!entries.contains_key(forbidden), "unexpected {forbidden}");
    }
    assert_no_secrets_in_entries(&entries);
    let mzd_text = String::from_utf8_lossy(&entries["logs/mzdd.log"]);
    assert!(mzd_text.contains("vip_ready ok") && mzd_text.contains("<redacted-private-key>"));

    let red = String::from_utf8(redact_log_bytes(b"passphrase=abc12345 ok=1\n")).unwrap();
    assert_eq!(red, "passphrase=<redacted> ok=1\n");

    // Single-quoted secret values and quoted Bearer tokens must also be redacted
    let single_q = String::from_utf8(redact_log_bytes(
        b"psk='HomePass123' wifi_psk='SingleSecret!' 'psk': 'DictVal99'\n\
          Bearer \"QuotedBearerTok1\" and Bearer 'SingleBearerTok2' end\n",
    ))
    .unwrap();
    for secret in [
        "HomePass123",
        "SingleSecret!",
        "DictVal99",
        "QuotedBearerTok1",
        "SingleBearerTok2",
    ] {
        assert!(
            !single_q.contains(secret),
            "single/quoted secret {secret:?} leaked: {single_q}"
        );
    }
    assert!(single_q.contains("psk='<redacted>'"));
    assert!(single_q.contains("wifi_psk='<redacted>'"));
    assert!(single_q.contains("Bearer \"<redacted>\""));
    assert!(single_q.contains("Bearer '<redacted>'"));

    // Verify real system `tar -tzf` parses our POSIX ustar gzip stream cleanly
    let tar_path = td.path().join("bundle.tar.gz");
    fs::write(&tar_path, &bundle.gz_bytes).unwrap();
    if let Ok(out) = std::process::Command::new("tar")
        .args(["-tzf"])
        .arg(&tar_path)
        .output()
        && out.status.success()
    {
        let listing = String::from_utf8_lossy(&out.stdout);
        assert!(listing.contains("meta.json") && listing.contains("logs/telemetry.jsonl"));
    }
}

fn assert_no_secrets_in_entries(entries: &BTreeMap<String, Vec<u8>>) {
    for (name, bytes) in entries {
        let text = String::from_utf8_lossy(bytes);
        for secret in [
            "HomeSecretPass123",
            "JsonSecretPass99",
            "gl_secret_tok_777",
            "eyJhbGciOiJub25lIn0.secretpayload",
            "inline_bearer_secret_42",
            "0123456789ABCDEF0123456789ABCDEF",
            "SENSITIVE_KEY_MATERIAL_LINE",
            "MustNeverBundle",
            "OUTSIDE_SYMLINK_SECRET",
        ] {
            assert!(
                !text.contains(secret),
                "secret {secret:?} leaked into archive entry {name}"
            );
        }
    }
}

#[test]
fn cleanup_shutdown_tail_respects_live_usb_guard_and_allowlist() {
    let td = TempDir::new("tail-clean");
    let tail_dir = td.path().join("p3-persist/diag-tail/last-shutdown");
    fs::create_dir_all(&tail_dir).unwrap();
    fs::write(tail_dir.join("meta.txt"), "acc_off_clean=1\n").unwrap();
    fs::write(tail_dir.join("mzdd-flight-recorder.txt"), "ring_tail=ok\n").unwrap();
    let uploaded = vec![
        "meta.txt".to_string(),
        "mzdd-flight-recorder.txt".to_string(),
    ];

    assert_eq!(
        cleanup_shutdown_tail_after_upload(&tail_dir, &uploaded, true).unwrap(),
        0
    );
    assert!(tail_dir.join("meta.txt").exists());
    assert_eq!(
        cleanup_shutdown_tail_after_upload(&tail_dir, &uploaded, false).unwrap(),
        2
    );
    assert!(!tail_dir.join("meta.txt").exists());
    assert!(!tail_dir.join("mzdd-flight-recorder.txt").exists());
}

#[test]
fn ram_log_bundler_enforces_strict_compressed_size_cap() {
    let cap_td = TempDir::new("cap");
    let cap_tmp = cap_td.path().join("tmp");
    fs::create_dir_all(&cap_tmp).unwrap();
    let mut pseudo = Vec::with_capacity(64 * 1024);
    let mut x = 0x1234_5678u32;
    for _ in 0..(64 * 1024) {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        pseudo.push(b'!' + ((x >> 24) as u8 % 90));
    }
    fs::write(cap_tmp.join("hostapd.log"), &pseudo).unwrap();
    let cap_sources = LogBundleSources {
        tmp_dir: cap_tmp,
        guest_logs_dir: cap_td.path().join("none-g"),
        shutdown_tail_dir: cap_td.path().join("none-t"),
        run_live_commands: false,
        max_compressed_bytes: 4 * 1024,
        ..LogBundleSources::default()
    };
    let capped = build_ram_log_bundle(&cap_sources).unwrap();
    assert!(capped.gz_bytes.len() <= 4 * 1024);
    let cap_entries = extract_tar_gz_entries(&capped.gz_bytes);
    assert!(cap_entries.contains_key("meta.json"));
}

#[test]
fn diag_queue_enforces_gates_sibling_path_fifo_eviction_and_park_sync_flow() {
    let td = TempDir::new("queue");
    let guest_dir = td.path().join("mzd/guest/greenlight");
    let queue_dir = td.path().join("mzd/diag-queue");

    let bad_q = DiagQueue::new(DiagQueueConfig {
        queue_dir: guest_dir.join("diag-queue"),
        ..DiagQueueConfig::default()
    });
    assert!(matches!(
        bad_q.assert_outside_guest_dir(&guest_dir),
        Err(LogBundleError::QueuePolicy(_))
    ));

    let q = DiagQueue::new(DiagQueueConfig {
        queue_dir: queue_dir.clone(),
        max_bundles: 3,
        max_total_bytes: 300,
        min_free_bytes: 1024,
    });
    q.assert_outside_guest_dir(&guest_dir).unwrap();

    // Blocked when !p4_rw_ready or live_usb
    assert!(matches!(
        q.enqueue(
            DiagQueueGate {
                p4_rw_ready: false,
                live_usb: false
            },
            "b1.tar.gz",
            &[1u8; 80]
        ),
        Err(LogBundleError::QueueBlocked(_))
    ));
    assert!(matches!(
        q.enqueue(
            DiagQueueGate {
                p4_rw_ready: true,
                live_usb: true
            },
            "b1.tar.gz",
            &[1u8; 80]
        ),
        Err(LogBundleError::QueueBlocked(_))
    ));
    assert!(!queue_dir.exists());

    // Free-space floor fails closed WITHOUT destroying existing queued bundles
    let tight_dir = td.path().join("tight-free");
    let seed_q = DiagQueue::new(DiagQueueConfig {
        queue_dir: tight_dir.clone(),
        max_bundles: 2,
        max_total_bytes: 512,
        min_free_bytes: 1024,
    });
    let rw_gate_seed = DiagQueueGate {
        p4_rw_ready: true,
        live_usb: false,
    };
    seed_q
        .enqueue(rw_gate_seed, "keep-001.tar.gz", &[7u8; 64])
        .unwrap();
    seed_q
        .enqueue(rw_gate_seed, "keep-002.tar.gz", &[8u8; 64])
        .unwrap();
    let tight_free_q = DiagQueue::new(DiagQueueConfig {
        queue_dir: tight_dir,
        max_bundles: 2,
        max_total_bytes: 512,
        min_free_bytes: u64::MAX / 2,
    });
    assert!(matches!(
        tight_free_q.enqueue(rw_gate_seed, "b3.tar.gz", &[9u8; 64]),
        Err(LogBundleError::InsufficientFreeSpace { .. })
    ));
    let preserved: Vec<String> = tight_free_q
        .list_queued()
        .unwrap()
        .into_iter()
        .map(|b| b.filename)
        .collect();
    assert_eq!(preserved, vec!["keep-001.tar.gz", "keep-002.tar.gz"]);

    // FIFO oldest eviction across count cap (3) and byte cap (300 B)
    let rw_gate = DiagQueueGate {
        p4_rw_ready: true,
        live_usb: false,
    };
    q.enqueue(rw_gate, "drive-001.tar.gz", &[1u8; 90]).unwrap();
    q.enqueue(rw_gate, "drive-002.tar.gz", &[2u8; 90]).unwrap();
    q.enqueue(rw_gate, "drive-003.tar.gz", &[3u8; 90]).unwrap();
    let res4 = q.enqueue(rw_gate, "drive-004.tar.gz", &[4u8; 90]).unwrap();
    assert_eq!(res4.evicted_files, vec!["drive-001.tar.gz".to_string()]);
    let names: Vec<String> = q
        .list_queued()
        .unwrap()
        .into_iter()
        .map(|b| b.filename)
        .collect();
    assert_eq!(
        names,
        vec!["drive-002.tar.gz", "drive-003.tar.gz", "drive-004.tar.gz"]
    );
}

#[test]
fn sync_drive_logs_on_park_queues_away_and_sweeps_cleanly_at_home() {
    let td = TempDir::new("park-sync");
    let rw_gate = DiagQueueGate {
        p4_rw_ready: true,
        live_usb: false,
    };

    // 1) Away from home (uploader=None) queues to p4 and leaves last-shutdown intact
    let tmp_dir = td.path().join("ram-tmp");
    let tail_dir = td.path().join("p3/diag-tail/last-shutdown");
    fs::create_dir_all(&tmp_dir).unwrap();
    fs::create_dir_all(&tail_dir).unwrap();
    fs::write(tmp_dir.join("mzdd.log"), "drive1 ok\n").unwrap();
    fs::write(tail_dir.join("meta.txt"), "prev_ok=1\n").unwrap();

    let sources = LogBundleSources {
        tmp_dir: tmp_dir.clone(),
        guest_logs_dir: td.path().join("no-guest"),
        shutdown_tail_dir: tail_dir.clone(),
        run_live_commands: false,
        ..LogBundleSources::default()
    };
    let park_q = DiagQueue::new(DiagQueueConfig {
        queue_dir: td.path().join("park-queue"),
        max_bundles: 5,
        max_total_bytes: 4 * 1024 * 1024,
        min_free_bytes: 1024,
    });
    let away = sync_drive_logs_on_park(
        &sources,
        &park_q,
        rw_gate,
        "http://10.0.0.50:8788/upload",
        None,
        None,
    )
    .unwrap();
    assert!(!away.live_uploaded);
    assert!(away.queued_offline);
    assert_eq!(park_q.list_queued().unwrap().len(), 1);
    assert!(tail_dir.join("meta.txt").exists());

    // 2) Return home (uploader=Some): streams live bundle from RAM, sweeps queued bundle, cleans tail!
    let mut mock_up = MockLogUploader::default();
    let home = sync_drive_logs_on_park(
        &sources,
        &park_q,
        rw_gate,
        "http://10.0.0.50:8788/upload",
        Some("tok_home_1"),
        Some(&mut mock_up),
    )
    .unwrap();
    assert!(home.live_uploaded);
    assert!(!home.queued_offline);
    assert_eq!(home.queued_bundles_flushed, 1);
    assert_eq!(home.shutdown_tail_files_cleaned, 1);
    assert_eq!(mock_up.uploads.len(), 2);
    assert!(park_q.list_queued().unwrap().is_empty());
    assert!(!tail_dir.join("meta.txt").exists());

    // 3) Next home park with empty queue writes ZERO files to park_q!
    let home2 = sync_drive_logs_on_park(
        &sources,
        &park_q,
        rw_gate,
        "http://10.0.0.50:8788/upload",
        None,
        Some(&mut mock_up),
    )
    .unwrap();
    assert!(home2.live_uploaded);
    assert_eq!(home2.queued_bundles_flushed, 0);
    assert!(park_q.list_queued().unwrap().is_empty());
}

type CapturedRequest = (String, BTreeMap<String, String>, Vec<u8>);

fn spawn_mock_http_receiver(
    status_line: &'static str,
) -> (u16, thread::JoinHandle<CapturedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        let hdr_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read(&mut chunk).unwrap();
            if n == 0 {
                break buf.len();
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..hdr_end]).into_owned();
        let mut lines = head.split("\r\n");
        let req_line = lines.next().unwrap_or("").to_string();
        let mut headers = BTreeMap::new();
        for ln in lines {
            if let Some((k, v)) = ln.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let body_start = (hdr_end + 4).min(buf.len());
        let expected_len: usize = headers
            .get("content-length")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        while buf.len() < body_start + expected_len {
            let n = stream.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let body = buf[body_start..body_start + expected_len].to_vec();
        let resp =
            format!("HTTP/1.1 {status_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK");
        stream.write_all(resp.as_bytes()).unwrap();
        let _ = stream.flush();
        (req_line, headers, body)
    });
    (port, handle)
}

#[test]
fn pure_rust_http_uploader_put_post_error_cancel_and_ca_checks() {
    let payload = b"\x1f\x8b\x08\x00fake-gzip-payload-bytes";

    // 1. PUT /upload/<filename> (mini fw-upload compatible)
    let (port, srv) = spawn_mock_http_receiver("201 Created");
    let mut uploader = HttpLogUploader::new(HttpUploadConfig {
        method: UploadMethod::PutWithFilename,
        url_policy: UploadUrlPolicy::AllowLoopbackForTests,
        ..HttpUploadConfig::default()
    });
    let receipt = uploader
        .upload_bundle(
            &format!("http://127.0.0.1:{port}/upload"),
            "drive-test-1.tar.gz",
            payload,
            Some("secret_bearer_xyz"),
        )
        .unwrap();
    assert_eq!(receipt.status, 201);
    assert_eq!(receipt.bytes_sent, payload.len());
    let (req_line, headers, body) = srv.join().unwrap();
    assert_eq!(req_line, "PUT /upload/drive-test-1.tar.gz HTTP/1.1");
    assert_eq!(
        headers.get("authorization").map(String::as_str),
        Some("Bearer secret_bearer_xyz")
    );
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("application/gzip")
    );
    assert_eq!(body, payload);

    // 2. POST /ingest
    let (port2, srv2) = spawn_mock_http_receiver("200 OK");
    let mut post_up = HttpLogUploader::new(HttpUploadConfig {
        method: UploadMethod::Post,
        url_policy: UploadUrlPolicy::AllowLoopbackForTests,
        ..HttpUploadConfig::default()
    });
    let r2 = post_up
        .upload_bundle(
            &format!("http://127.0.0.1:{port2}/ingest"),
            "drive-test-2.tar.gz",
            payload,
            None,
        )
        .unwrap();
    assert_eq!(r2.status, 200);
    let (req_line2, headers2, body2) = srv2.join().unwrap();
    assert_eq!(req_line2, "POST /ingest HTTP/1.1");
    assert_eq!(
        headers2.get("x-greenlight-filename").map(String::as_str),
        Some("drive-test-2.tar.gz")
    );
    assert_eq!(body2, payload);

    // 3. Non-2xx returns error WITHOUT leaking bearer token
    let (port3, srv3) = spawn_mock_http_receiver("500 Internal Server Error");
    let err = uploader
        .upload_bundle(
            &format!("http://127.0.0.1:{port3}/upload"),
            "drive-test-3.tar.gz",
            payload,
            Some("never_leak_token_999"),
        )
        .unwrap_err();
    let _ = srv3.join().unwrap();
    assert!(err.to_string().contains("500"));
    assert!(!err.to_string().contains("never_leak_token_999"));

    // 4. Production Strict policy rejects loopback 127.0.0.1 fail-closed
    let mut strict_up = HttpLogUploader::default();
    assert!(
        strict_up
            .upload_bundle(
                "http://127.0.0.1:8788/upload",
                "drive.tar.gz",
                payload,
                None
            )
            .is_err()
    );

    // 5. Cooperative cancel flag aborts immediately
    let cancel = Arc::new(AtomicBool::new(true));
    let mut cancel_up = HttpLogUploader::new(HttpUploadConfig {
        url_policy: UploadUrlPolicy::AllowLoopbackForTests,
        ..HttpUploadConfig::default()
    })
    .with_cancel_flag(cancel);
    assert_eq!(
        cancel_up.upload_bundle("http://127.0.0.1:9/upload", "drive.tar.gz", payload, None),
        Err(LogBundleError::Cancelled)
    );

    // 6. CA bundle loader rejects empty, garbage, missing, and symlink files
    let td = TempDir::new("ca-check");
    let empty_ca = td.path().join("empty.crt");
    fs::write(&empty_ca, b"").unwrap();
    assert!(load_pem_root_certs(&empty_ca).is_err());

    let bad_ca = td.path().join("bad.crt");
    fs::write(&bad_ca, b"not a pem certificate").unwrap();
    assert!(load_pem_root_certs(&bad_ca).is_err());

    let sym_ca = td.path().join("sym.crt");
    symlink(&bad_ca, &sym_ca).unwrap();
    assert!(load_pem_root_certs(&sym_ca).is_err());
}
