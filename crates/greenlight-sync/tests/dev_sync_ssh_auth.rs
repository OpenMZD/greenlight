// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for pure-Rust OpenSSH certificate parsing (`PROTOCOL.certkeys`),
//! ADB-style `SshAuthBroker` (`0600` Unix socket + 60 s Authorize Window + max 1 in-flight +
//! native `authorized_keys` persistence), and `greenlightd ssh-auth` `AuthorizedKeysCommand` CLI.

use greenlight_sync::{
    Ed25519SigningKey, SshAuthBroker, SshAuthBrokerConfig, SshAuthDecision, authorized_keys_path,
    base64_decode_strict, base64_encode, config_path, count_authorized_keys_file,
    detect_optional_host_certificate, evaluate_ssh_auth, format_openssh_ed25519_public,
    format_ssh_sha256_fingerprint, generate_openssh_ed25519_keypair, parse_openssh_host_cert,
    parse_openssh_user_cert, parse_ssh_auth_cli_args,
};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static AUTH_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = AUTH_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gl-sync-sshauth-{tag}-{}-{id}", std::process::id()));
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

fn push_ssh_str(dst: &mut Vec<u8>, data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    dst.extend_from_slice(data);
}

fn ed25519_wire_pubkey(seed_byte: u8) -> Vec<u8> {
    let sk = Ed25519SigningKey::from_seed([seed_byte; 32]);
    let mut blob = Vec::with_capacity(51);
    push_ssh_str(&mut blob, b"ssh-ed25519");
    push_ssh_str(&mut blob, &sk.public_key().0);
    blob
}

fn build_synthetic_ed25519_cert(
    user_seed: u8,
    ca_seed: u8,
    cert_kind: u32,
    key_id: &str,
    principals: &[&str],
) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let user_sk = Ed25519SigningKey::from_seed([user_seed; 32]);
    let ca_sk = Ed25519SigningKey::from_seed([ca_seed; 32]);
    let user_wire = ed25519_wire_pubkey(user_seed);
    let ca_wire = ed25519_wire_pubkey(ca_seed);

    let mut cert = Vec::new();
    push_ssh_str(&mut cert, b"ssh-ed25519-cert-v01@openssh.com");
    push_ssh_str(&mut cert, &[0xaa; 32]);
    push_ssh_str(&mut cert, &user_sk.public_key().0);
    cert.extend_from_slice(&42u64.to_be_bytes());
    cert.extend_from_slice(&cert_kind.to_be_bytes());
    push_ssh_str(&mut cert, key_id.as_bytes());

    let mut pbuf = Vec::new();
    for p in principals {
        push_ssh_str(&mut pbuf, p.as_bytes());
    }
    push_ssh_str(&mut cert, &pbuf);
    cert.extend_from_slice(&1_700_000_000u64.to_be_bytes());
    cert.extend_from_slice(&1_800_000_000u64.to_be_bytes());
    push_ssh_str(&mut cert, b"");
    push_ssh_str(&mut cert, b"");
    push_ssh_str(&mut cert, b"");
    push_ssh_str(&mut cert, &ca_wire);

    let sig = ca_sk.sign(&cert);
    let mut sig_blob = Vec::new();
    push_ssh_str(&mut sig_blob, b"ssh-ed25519");
    push_ssh_str(&mut sig_blob, &sig.0);
    push_ssh_str(&mut cert, &sig_blob);
    (cert, user_wire, ca_wire)
}

#[test]
fn openssh_cert_parser_extracts_ca_fingerprint_key_id_principals_and_rejects_host_certs() {
    let (cert_blob, user_wire, ca_wire) =
        build_synthetic_ed25519_cert(0x11, 0x22, 1, "alex-yubikey-2026", &["root", "dev"]);
    let parsed = parse_openssh_user_cert("ssh-ed25519-cert-v01@openssh.com", &cert_blob).unwrap();
    assert_eq!(parsed.serial, 42);
    assert_eq!(parsed.key_id, "alex-yubikey-2026");
    assert_eq!(parsed.valid_principals, vec!["root", "dev"]);
    assert_eq!(parsed.ca_key_type, "ssh-ed25519");
    assert_eq!(parsed.ca_pubkey_raw, ca_wire);
    assert_eq!(parsed.ca_pubkey_b64, base64_encode(&ca_wire));
    assert_eq!(
        parsed.ca_fingerprint,
        format_ssh_sha256_fingerprint(&ca_wire)
    );
    // OpenSSH `sshd` `%f` and `ssh-keygen -lf` hash the plain subject public key (`force_plain=1`),
    // NOT the raw certificate wire blob!
    assert_eq!(
        parsed.cert_fingerprint,
        format_ssh_sha256_fingerprint(&user_wire)
    );
    assert_ne!(
        parsed.cert_fingerprint,
        format_ssh_sha256_fingerprint(&cert_blob)
    );
    assert!(parsed.ca_fingerprint.starts_with("SHA256:"));
    assert!(!parsed.ca_fingerprint.ends_with('='));

    // Reject host certificates (type == 2) fail-closed
    let (host_cert, _, _) = build_synthetic_ed25519_cert(0x11, 0x22, 2, "host-1", &["car.local"]);
    assert!(parse_openssh_user_cert("ssh-ed25519-cert-v01@openssh.com", &host_cert).is_err());

    // Reject trailing garbage bytes
    let mut bad_trailing = cert_blob.clone();
    bad_trailing.push(0x00);
    assert!(parse_openssh_user_cert("ssh-ed25519-cert-v01@openssh.com", &bad_trailing).is_err());
}

#[test]
fn openssh_cert_fingerprint_matches_real_ssh_keygen_lf_across_key_types() {
    let td = TempDir::new("real-cert");
    let ca_priv = td.path().join("ca_ed25519");
    let (ca_pem, ca_pub_line) = generate_openssh_ed25519_keypair("test-ca").unwrap();
    let expected_ca_b64 = ca_pub_line.split_whitespace().nth(1).unwrap();
    fs::write(&ca_priv, &ca_pem).unwrap();
    fs::set_permissions(&ca_priv, fs::Permissions::from_mode(0o600)).unwrap();

    // Cross-check Ed25519, ECDSA (nistp256), and RSA certificates directly against `ssh-keygen -lf`
    let cases: &[(&str, &[&str])] = &[
        ("ed25519", &["-t", "ed25519"]),
        ("ecdsa", &["-t", "ecdsa", "-b", "256"]),
        ("rsa", &["-t", "rsa", "-b", "2048"]),
    ];
    for (name, gen_flags) in cases {
        let user_priv = td.path().join(format!("user_{name}"));
        let user_pub = td.path().join(format!("user_{name}.pub"));
        let Ok(gen_out) = Command::new("ssh-keygen")
            .args(*gen_flags)
            .args(["-N", "", "-q", "-f"])
            .arg(&user_priv)
            .output()
        else {
            return;
        };
        if !gen_out.status.success() {
            return;
        }
        let sign_out = Command::new("ssh-keygen")
            .args(["-s"])
            .arg(&ca_priv)
            .args(["-I", "real-id-01", "-n", "root,ops", "-V", "-1m:+1h"])
            .arg(&user_pub)
            .output()
            .unwrap();
        assert!(sign_out.status.success());

        let cert_file = td.path().join(format!("user_{name}-cert.pub"));
        let lf_out = Command::new("ssh-keygen")
            .args(["-lf"])
            .arg(&cert_file)
            .output()
            .unwrap();
        assert!(lf_out.status.success());
        let lf_stdout = String::from_utf8(lf_out.stdout).unwrap();
        let ssh_keygen_fp = lf_stdout.split_whitespace().nth(1).unwrap();

        let cert_line = fs::read_to_string(&cert_file).unwrap();
        let mut parts = cert_line.split_whitespace();
        let ct = parts.next().unwrap();
        let cb64 = parts.next().unwrap();
        let raw = base64_decode_strict(cb64).unwrap();
        let real_parsed = parse_openssh_user_cert(ct, &raw).unwrap();
        assert_eq!(real_parsed.key_id, "real-id-01");
        assert_eq!(real_parsed.valid_principals, vec!["root", "ops"]);
        assert_eq!(real_parsed.ca_key_type, "ssh-ed25519");
        assert_eq!(real_parsed.ca_pubkey_b64, expected_ca_b64);
        assert_eq!(
            real_parsed.cert_fingerprint, ssh_keygen_fp,
            "cert_fingerprint must match OpenSSH `ssh-keygen -lf` / `%f` for {name}"
        );
    }
}

#[test]
fn openssh_host_cert_matches_real_ssh_keygen_h() {
    let td = TempDir::new("real-host-cert");
    let ca_priv = td.path().join("host_ca");
    let (ca_pem, _) = generate_openssh_ed25519_keypair("test-host-ca").unwrap();
    fs::write(&ca_priv, &ca_pem).unwrap();
    fs::set_permissions(&ca_priv, fs::Permissions::from_mode(0o600)).unwrap();

    let host_priv = td.path().join("ssh_host_ed25519_key");
    let host_pub = td.path().join("ssh_host_ed25519_key.pub");
    let (host_pem, host_pub_line) = generate_openssh_ed25519_keypair("greenlight-host").unwrap();
    fs::write(&host_priv, &host_pem).unwrap();
    fs::set_permissions(&host_priv, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&host_pub, format!("{host_pub_line}\n")).unwrap();

    let Ok(sign_out) = Command::new("ssh-keygen")
        .args(["-s"])
        .arg(&ca_priv)
        .args(["-I", "cmu-host-01", "-h", "-n", "192.0.2.10,*.car.example"])
        .arg(&host_pub)
        .output()
    else {
        return;
    };
    if !sign_out.status.success() {
        return;
    }

    let cert_file = td.path().join("ssh_host_ed25519_key-cert.pub");
    let cert_line = fs::read_to_string(&cert_file).unwrap();
    let mut parts = cert_line.split_whitespace();
    let ct = parts.next().unwrap();
    let raw = base64_decode_strict(parts.next().unwrap()).unwrap();
    let parsed = parse_openssh_host_cert(ct, &raw).unwrap();
    assert_eq!(parsed.key_id, "cmu-host-01");
    assert_eq!(parsed.valid_principals, vec!["192.0.2.10", "*.car.example"]);
    assert_eq!(parsed.ca_key_type, "ssh-ed25519");
    assert!(parse_openssh_user_cert(ct, &raw).is_err());
    assert_eq!(
        detect_optional_host_certificate(&host_priv),
        Some(cert_file.clone())
    );

    // Also verify an ECDSA P-256 host CA (common CA default) signing our Ed25519 host key.
    let ecdsa_ca = td.path().join("host_ca_ecdsa");
    let gen_ca = Command::new("ssh-keygen")
        .args(["-q", "-t", "ecdsa", "-b", "256", "-N", "", "-f"])
        .arg(&ecdsa_ca)
        .output()
        .unwrap();
    assert!(gen_ca.status.success());
    let sign_ecdsa = Command::new("ssh-keygen")
        .args(["-s"])
        .arg(&ecdsa_ca)
        .args(["-I", "cmu-host-ecdsa", "-h", "-n", "192.0.2.10,2001:db8::1"])
        .arg(&host_pub)
        .output()
        .unwrap();
    assert!(sign_ecdsa.status.success());
    let ecdsa_line = fs::read_to_string(&cert_file).unwrap();
    let mut eparts = ecdsa_line.split_whitespace();
    let ect = eparts.next().unwrap();
    let eraw = base64_decode_strict(eparts.next().unwrap()).unwrap();
    let eparsed = parse_openssh_host_cert(ect, &eraw).unwrap();
    assert_eq!(eparsed.ca_key_type, "ecdsa-sha2-nistp256");
    assert_eq!(eparsed.valid_principals, vec!["192.0.2.10", "2001:db8::1"]);
    assert_eq!(
        detect_optional_host_certificate(&host_priv),
        Some(cert_file)
    );
}

#[test]
fn ssh_auth_broker_enforces_closed_window_allow_once_and_native_authorized_keys() {
    let td = TempDir::new("broker-plain");
    let sock = td.path().join("run/ssh-auth.sock");
    let state_dir = td.path().join("state");
    let auth_keys = authorized_keys_path(&state_dir);

    let broker = SshAuthBroker::start(SshAuthBrokerConfig::new(&sock, &auth_keys)).unwrap();
    assert_eq!(fs::metadata(&sock).unwrap().mode() & 0o777, 0o600);

    let key_wire = ed25519_wire_pubkey(0x31);
    let key_b64 = base64_encode(&key_wire);
    let fp = format_ssh_sha256_fingerprint(&key_wire);

    // 1. Closed window -> immediate Deny
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &key_b64,
            &fp,
            &sock,
            Duration::from_secs(2)
        ),
        None
    );

    // 2. Non-root user or spoofed fingerprint -> immediate Deny even when window is open
    broker.open_authorize_window(Some(Duration::from_secs(30)));
    assert_eq!(
        evaluate_ssh_auth(
            "guest",
            "ssh-ed25519",
            &key_b64,
            &fp,
            &sock,
            Duration::from_secs(2)
        ),
        None
    );
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &key_b64,
            "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            &sock,
            Duration::from_secs(2)
        ),
        None
    );

    // 3. AllowOnce -> succeeds for OpenSSH's 2-phase probe + signed auth without writing disk
    let (s1, k1, f1) = (sock.clone(), key_b64.clone(), fp.clone());
    let helper_once = thread::spawn(move || {
        evaluate_ssh_auth("root", "ssh-ed25519", &k1, &f1, &s1, Duration::from_secs(5))
    });
    let prompt1 = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(prompt1.fingerprint, fp);
    assert!(!prompt1.is_certificate);
    let persisted1 = broker
        .respond(prompt1.request_id, SshAuthDecision::AllowOnce)
        .unwrap();
    assert!(persisted1.is_none());
    let line1 = helper_once.join().unwrap().unwrap();
    assert_eq!(line1, format!("ssh-ed25519 {key_b64}"));
    // Immediate 2nd signed-auth call from the same ssh login consumes the 1-shot grace via CLI parser
    let grace_inv = parse_ssh_auth_cli_args(&[
        "--sock".to_string(),
        sock.to_string_lossy().into_owned(),
        "root".to_string(),
        "ssh-ed25519".to_string(),
        key_b64.clone(),
        fp.clone(),
    ])
    .unwrap();
    assert_eq!(
        evaluate_ssh_auth(
            &grace_inv.user,
            &grace_inv.key_type,
            &grace_inv.key_blob_b64,
            &grace_inv.fingerprint,
            &grace_inv.sock_path,
            Duration::from_secs(5),
        ),
        Some(line1)
    );
    assert!(broker.try_recv_prompt().is_err());
    assert!(!auth_keys.exists());
    assert!(!config_path(&state_dir).exists());

    // 4. AlwaysAllow -> atomically appends to 0600 authorized_keys, closes window, zero dev-sync.json writes
    let (s2, k2, f2) = (sock.clone(), key_b64.clone(), fp.clone());
    let helper_always = thread::spawn(move || {
        evaluate_ssh_auth("root", "ssh-ed25519", &k2, &f2, &s2, Duration::from_secs(5))
    });
    let prompt2 = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    let persisted2 = broker
        .respond(prompt2.request_id, SshAuthDecision::AlwaysAllow)
        .unwrap()
        .unwrap();
    let expected_line = format!("ssh-ed25519 {key_b64}");
    assert_eq!(persisted2, expected_line);
    assert!(broker.authorize_window_remaining().is_none());
    assert_eq!(helper_always.join().unwrap(), Some(expected_line.clone()));

    assert_eq!(fs::metadata(&auth_keys).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::read_to_string(&auth_keys).unwrap(),
        format!("{expected_line}\n")
    );
    assert_eq!(count_authorized_keys_file(&auth_keys), 1);
    assert!(!config_path(&state_dir).exists());

    // 5. With Authorize Window closed, AuthorizedKeysCommand returns None (and run_ssh_auth_cli
    //    exits 0 with empty stdout) because OpenSSH matches `<state_dir>/authorized_keys` natively!
    let closed_args = vec![
        "--sock".to_string(),
        sock.to_string_lossy().into_owned(),
        "root".to_string(),
        "ssh-ed25519".to_string(),
        key_b64.clone(),
        fp.clone(),
    ];
    let closed_inv = parse_ssh_auth_cli_args(&closed_args).unwrap();
    assert_eq!(
        evaluate_ssh_auth(
            &closed_inv.user,
            &closed_inv.key_type,
            &closed_inv.key_blob_b64,
            &closed_inv.fingerprint,
            &closed_inv.sock_path,
            Duration::from_secs(2),
        ),
        None
    );
    assert_eq!(greenlight_sync::run_ssh_auth_cli(&closed_args), 0);
}

#[test]
fn ssh_auth_broker_handles_ca_cert_trust_concurrency_and_window_abort() {
    let td = TempDir::new("broker-cert");
    let sock = td.path().join("run/ssh-auth.sock");
    let state_dir = td.path().join("state");
    let auth_keys = authorized_keys_path(&state_dir);

    let broker = SshAuthBroker::start(SshAuthBrokerConfig::new(&sock, &auth_keys)).unwrap();
    broker.open_authorize_window(Some(Duration::from_secs(30)));

    let (cert_blob, user_wire, ca_wire) =
        build_synthetic_ed25519_cert(0x41, 0x42, 1, "yubikey-cert", &["root"]);
    let cert_b64 = base64_encode(&cert_blob);
    let cert_fp = format_ssh_sha256_fingerprint(&user_wire);
    let wrong_raw_blob_fp = format_ssh_sha256_fingerprint(&cert_blob);
    let ca_b64 = base64_encode(&ca_wire);
    let ca_fp = format_ssh_sha256_fingerprint(&ca_wire);

    // Passing SHA256(raw_cert_blob) instead of OpenSSH `%f` (plain subject key hash) fails closed!
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert_b64,
            &wrong_raw_blob_fp,
            &sock,
            Duration::from_secs(2)
        ),
        None
    );

    // 1. First cert request arrives -> parks on prompt; concurrent second attempt MUST Deny immediately!
    let (s1, cb1, cf1) = (sock.clone(), cert_b64.clone(), cert_fp.clone());
    let req1 = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cb1,
            &cf1,
            &s1,
            Duration::from_secs(5),
        )
    });
    let prompt = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    assert!(prompt.is_certificate);
    assert_eq!(prompt.cert_key_id.as_deref(), Some("yubikey-cert"));
    assert_eq!(prompt.cert_principals, vec!["root"]);
    assert_eq!(prompt.ca_fingerprint.as_deref(), Some(ca_fp.as_str()));

    // Concurrent second attempt while first prompt is in-flight is rejected immediately
    let other_wire = ed25519_wire_pubkey(0x77);
    let other_b64 = base64_encode(&other_wire);
    let other_fp = format_ssh_sha256_fingerprint(&other_wire);
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &other_b64,
            &other_fp,
            &sock,
            Duration::from_secs(2)
        ),
        None
    );

    // 2. TrustCa atomically appends `cert-authority,principals="root" <ca_type> <ca_blob>` to
    //    native `authorized_keys` (`0600`), closes window, and returns the exact OpenSSH line!
    let expected_ca_line = format!("cert-authority,principals=\"root\" ssh-ed25519 {ca_b64}");
    let saved = broker
        .respond(prompt.request_id, SshAuthDecision::TrustCa)
        .unwrap()
        .unwrap();
    assert_eq!(saved, expected_ca_line);
    assert_eq!(req1.join().unwrap(), Some(expected_ca_line.clone()));
    assert!(broker.authorize_window_remaining().is_none());
    assert_eq!(fs::metadata(&auth_keys).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::read_to_string(&auth_keys).unwrap(),
        format!("{expected_ca_line}\n")
    );
    assert_eq!(count_authorized_keys_file(&auth_keys), 1);

    // 3. With Authorize Window closed, helper returns None (OpenSSH evaluates `authorized_keys` natively)
    let (cert2, user2_wire, _) =
        build_synthetic_ed25519_cert(0x43, 0x42, 1, "second-laptop", &["guest"]);
    let cert2_b64 = base64_encode(&cert2);
    let cert2_fp = format_ssh_sha256_fingerprint(&user2_wire);
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert2_b64,
            &cert2_fp,
            &sock,
            Duration::from_secs(2)
        ),
        None
    );

    // 3b. AlwaysAllow on an untrusted OpenSSH cert fails closed (must use AllowOnce or TrustCa)
    broker.open_authorize_window(Some(Duration::from_secs(30)));
    let (cert_untrusted, untrusted_user_wire, _) =
        build_synthetic_ed25519_cert(0x55, 0x56, 1, "other-ca-cert", &["root"]);
    let cu_b64 = base64_encode(&cert_untrusted);
    let cu_fp = format_ssh_sha256_fingerprint(&untrusted_user_wire);
    let (su, cbu, cfu) = (sock.clone(), cu_b64, cu_fp);
    let req_bad_decision = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cbu,
            &cfu,
            &su,
            Duration::from_secs(5),
        )
    });
    let p_cert = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    assert!(
        broker
            .respond(p_cert.request_id, SshAuthDecision::AlwaysAllow)
            .is_err()
    );
    assert_eq!(req_bad_decision.join().unwrap(), None);

    // Ensure format_openssh_ed25519_public matches our wire helper
    let sk = Ed25519SigningKey::from_seed([0x42; 32]);
    let pub_line = format_openssh_ed25519_public(&sk.public_key(), "");
    assert_eq!(pub_line, format!("ssh-ed25519 {ca_b64}"));
}

#[test]
fn ssh_auth_broker_window_close_and_explicit_deny_abort_inflight_prompts() {
    let td = TempDir::new("broker-abort");
    let sock = td.path().join("run/ssh-auth.sock");
    let auth_keys = authorized_keys_path(&td.path().join("state"));
    let broker = SshAuthBroker::start(SshAuthBrokerConfig::new(&sock, &auth_keys)).unwrap();

    let other_wire = ed25519_wire_pubkey(0x77);
    let other_b64 = base64_encode(&other_wire);
    let other_fp = format_ssh_sha256_fingerprint(&other_wire);

    // 1. Closing authorize window (Reverse / unpark) aborts an active in-flight prompt immediately with Deny!
    broker.open_authorize_window(Some(Duration::from_secs(30)));
    let (s3, k3, f3) = (sock.clone(), other_b64.clone(), other_fp.clone());
    let req_abort = thread::spawn(move || {
        evaluate_ssh_auth("root", "ssh-ed25519", &k3, &f3, &s3, Duration::from_secs(5))
    });
    let _p_abort = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    broker.close_authorize_window();
    assert_eq!(req_abort.join().unwrap(), None);

    // 2. Explicit Deny on screen returns None
    broker.open_authorize_window(Some(Duration::from_secs(30)));
    let (s4, k4, f4) = (sock.clone(), other_b64, other_fp);
    let req_deny = thread::spawn(move || {
        evaluate_ssh_auth("root", "ssh-ed25519", &k4, &f4, &s4, Duration::from_secs(5))
    });
    let p_deny = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    assert!(
        broker
            .respond(p_deny.request_id, SshAuthDecision::Deny)
            .unwrap()
            .is_none()
    );
    assert_eq!(req_deny.join().unwrap(), None);
}

fn run_prompted_decision(
    broker: &SshAuthBroker,
    sock: &Path,
    key_type: &str,
    key_b64: &str,
    fp: &str,
    decision: SshAuthDecision,
) -> Option<String> {
    let (s, kt, kb, f) = (
        sock.to_path_buf(),
        key_type.to_string(),
        key_b64.to_string(),
        fp.to_string(),
    );
    let handle =
        thread::spawn(move || evaluate_ssh_auth("root", &kt, &kb, &f, &s, Duration::from_secs(5)));
    let prompt = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(prompt.fingerprint, fp);
    broker.respond(prompt.request_id, decision).unwrap();
    handle.join().unwrap()
}

#[test]
fn ssh_auth_broker_allow_once_two_phase_grace_consumes_once_and_rejects_mismatch() {
    let td = TempDir::new("grace1");
    let sock = td.path().join("run/ssh-auth.sock");
    let auth_keys = authorized_keys_path(&td.path().join("state"));

    let broker = SshAuthBroker::start(SshAuthBrokerConfig::new(&sock, &auth_keys)).unwrap();
    broker.open_authorize_window(Some(Duration::from_secs(30)));

    let key_a_wire = ed25519_wire_pubkey(0x81);
    let key_a_b64 = base64_encode(&key_a_wire);
    let key_a_fp = format_ssh_sha256_fingerprint(&key_a_wire);
    let expected_a = format!("ssh-ed25519 {key_a_b64}");

    let key_b_wire = ed25519_wire_pubkey(0x82);
    let key_b_b64 = base64_encode(&key_b_wire);
    let key_b_fp = format_ssh_sha256_fingerprint(&key_b_wire);

    // 1. OpenSSH phase-1 public-key probe prompts once and driver selects AllowOnce (zero disk writes)
    let phase1 = run_prompted_decision(
        &broker,
        &sock,
        "ssh-ed25519",
        &key_a_b64,
        &key_a_fp,
        SshAuthDecision::AllowOnce,
    );
    assert_eq!(phase1, Some(expected_a.clone()));
    assert!(!auth_keys.exists());

    // 2. Spoofed fingerprint for Key A fails closed and MUST NOT consume Key A's grace
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &key_a_b64,
            "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
            &sock,
            Duration::from_secs(2),
        ),
        None
    );

    // 3. OpenSSH phase-2 signed auth with exact (root, ssh-ed25519, key_a_b64) hits grace in 0 ms
    //    with zero modal, consuming the single-use entry
    let t0 = Instant::now();
    let signed = evaluate_ssh_auth(
        "root",
        "ssh-ed25519",
        &key_a_b64,
        &key_a_fp,
        &sock,
        Duration::from_secs(2),
    );
    assert_eq!(signed, Some(expected_a.clone()));
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "phase-2 grace hit should be immediate"
    );
    assert!(broker.try_recv_prompt().is_err());

    // 4. Separate 3rd ssh connection with Key A requires fresh approval (grace already consumed)
    let third = run_prompted_decision(
        &broker,
        &sock,
        "ssh-ed25519",
        &key_a_b64,
        &key_a_fp,
        SshAuthDecision::Deny,
    );
    assert_eq!(third, None);

    // 5. Mismatched key_blob does NOT hit Key A's grace; explicit Deny clears unconsumed grace
    //    even while the Authorize Window stays open, and close_authorize_window() clears it too
    assert_eq!(
        run_prompted_decision(
            &broker,
            &sock,
            "ssh-ed25519",
            &key_a_b64,
            &key_a_fp,
            SshAuthDecision::AllowOnce,
        ),
        Some(expected_a.clone())
    );
    assert_eq!(
        run_prompted_decision(
            &broker,
            &sock,
            "ssh-ed25519",
            &key_b_b64,
            &key_b_fp,
            SshAuthDecision::Deny,
        ),
        None
    );
    // Key A must prompt fresh (grace was cleared by Deny), approve once again, then revoke via close
    assert_eq!(
        run_prompted_decision(
            &broker,
            &sock,
            "ssh-ed25519",
            &key_a_b64,
            &key_a_fp,
            SshAuthDecision::AllowOnce,
        ),
        Some(expected_a)
    );
    broker.close_authorize_window();
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &key_a_b64,
            &key_a_fp,
            &sock,
            Duration::from_secs(2),
        ),
        None
    );
}

#[test]
fn ssh_auth_broker_allow_once_grace_survives_window_expiry_scopes_certs_and_respects_ttl() {
    let td = TempDir::new("grace2");
    let sock = td.path().join("run/ssh-auth.sock");
    let auth_keys = authorized_keys_path(&td.path().join("state"));

    // 1. Natural window expiry right after AllowOnce still lets phase-2 complete within grace TTL;
    //    OpenSSH cert grace is scoped strictly to exact cert blob (NOT another cert from same CA)
    let broker = SshAuthBroker::start(SshAuthBrokerConfig::new(&sock, &auth_keys)).unwrap();
    let (cert1, u1_wire, ca_wire) =
        build_synthetic_ed25519_cert(0x91, 0x99, 1, "cert-once-1", &["root"]);
    let (cert2, u2_wire, _) = build_synthetic_ed25519_cert(0x92, 0x99, 1, "cert-once-2", &["root"]);
    let cert1_b64 = base64_encode(&cert1);
    let cert1_fp = format_ssh_sha256_fingerprint(&u1_wire);
    let cert2_b64 = base64_encode(&cert2);
    let cert2_fp = format_ssh_sha256_fingerprint(&u2_wire);
    let expected_ca = format!(
        "cert-authority,principals=\"root\" ssh-ed25519 {}",
        base64_encode(&ca_wire)
    );

    broker.open_authorize_window(Some(Duration::from_millis(120)));
    assert_eq!(
        run_prompted_decision(
            &broker,
            &sock,
            "ssh-ed25519-cert-v01@openssh.com",
            &cert1_b64,
            &cert1_fp,
            SshAuthDecision::AllowOnce,
        ),
        Some(expected_ca.clone())
    );

    thread::sleep(Duration::from_millis(180));
    assert!(broker.authorize_window_remaining().is_none());

    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert2_b64,
            &cert2_fp,
            &sock,
            Duration::from_secs(2),
        ),
        None
    );
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert1_b64,
            &cert1_fp,
            &sock,
            Duration::from_secs(2),
        ),
        Some(expected_ca)
    );
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert1_b64,
            &cert1_fp,
            &sock,
            Duration::from_secs(2),
        ),
        None
    );
    drop(broker);

    // 2. Short custom grace TTL expires cleanly so a late phase-2 call does NOT auto-approve
    let key_wire = ed25519_wire_pubkey(0x83);
    let key_b64 = base64_encode(&key_wire);
    let key_fp = format_ssh_sha256_fingerprint(&key_wire);
    let expected_key = format!("ssh-ed25519 {key_b64}");

    let sock_ttl = td.path().join("run/ttl.sock");
    let mut ttl_cfg = SshAuthBrokerConfig::new(&sock_ttl, &auth_keys);
    ttl_cfg.allow_once_grace = Duration::from_millis(80);
    let broker_ttl = SshAuthBroker::start(ttl_cfg).unwrap();
    broker_ttl.open_authorize_window(Some(Duration::from_millis(120)));

    assert_eq!(
        run_prompted_decision(
            &broker_ttl,
            &sock_ttl,
            "ssh-ed25519",
            &key_b64,
            &key_fp,
            SshAuthDecision::AllowOnce,
        ),
        Some(expected_key)
    );

    thread::sleep(Duration::from_millis(180));
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &key_b64,
            &key_fp,
            &sock_ttl,
            Duration::from_secs(2),
        ),
        None
    );
}
