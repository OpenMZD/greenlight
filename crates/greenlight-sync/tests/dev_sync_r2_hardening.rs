// SPDX-License-Identifier: GPL-3.0-or-later
//! Targeted regression tests for cancelable RAM log bundling, symlink-safe `mzd-wifi-ap` helper
//! resolution, `SshAuthBrokerConfig::ephemeral`, and `sshd_config` / `ssh-auth` CLI flags.

use greenlight_sync::{
    DevSyncConfig, Ed25519SigningKey, LogBundleError, LogBundleSources, SshAuthBroker,
    SshAuthBrokerConfig, SshAuthCommandConfig, SshAuthDecision, SshAuthLookupMode, base64_encode,
    build_ram_log_bundle_cancelable, evaluate_ssh_auth_opt, format_ssh_sha256_fingerprint,
    parse_ssh_auth_cli_args, render_sshd_config_with_auth, resolve_trusted_helper_path,
};
use std::fs;
use std::net::Ipv4Addr;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = PathBuf::from(format!("/tmp/gl-sync-r2-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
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

fn ssh_wire_str(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

fn build_ed25519_user_cert(
    ca: &Ed25519SigningKey,
    subject: &Ed25519SigningKey,
    key_id: &str,
) -> (Vec<u8>, Vec<u8>) {
    let mut subj_blob = Vec::new();
    ssh_wire_str(&mut subj_blob, b"ssh-ed25519");
    ssh_wire_str(&mut subj_blob, &subject.public_key().0);

    let mut ca_blob = Vec::new();
    ssh_wire_str(&mut ca_blob, b"ssh-ed25519");
    ssh_wire_str(&mut ca_blob, &ca.public_key().0);

    let mut principals = Vec::new();
    ssh_wire_str(&mut principals, b"root");

    let mut cert = Vec::new();
    ssh_wire_str(&mut cert, b"ssh-ed25519-cert-v01@openssh.com");
    ssh_wire_str(&mut cert, &[0x42u8; 32]);
    ssh_wire_str(&mut cert, &subject.public_key().0);
    cert.extend_from_slice(&1u64.to_be_bytes());
    cert.extend_from_slice(&1u32.to_be_bytes());
    ssh_wire_str(&mut cert, key_id.as_bytes());
    ssh_wire_str(&mut cert, &principals);
    cert.extend_from_slice(&0u64.to_be_bytes());
    cert.extend_from_slice(&u64::MAX.to_be_bytes());
    ssh_wire_str(&mut cert, &[]);
    ssh_wire_str(&mut cert, &[]);
    ssh_wire_str(&mut cert, &[]);
    ssh_wire_str(&mut cert, &ca_blob);

    let sig = ca.sign(&cert);
    let mut sig_blob = Vec::new();
    ssh_wire_str(&mut sig_blob, b"ssh-ed25519");
    ssh_wire_str(&mut sig_blob, &sig.0);
    ssh_wire_str(&mut cert, &sig_blob);
    (cert, subj_blob)
}

#[test]
fn p0_1_ram_log_bundle_cancelable_aborts_promptly() {
    let td = TempDir::new("bundle-cancel");
    let tmp = td.path().join("tmp");
    let guest = td.path().join("guest");
    let tail = td.path().join("tail");
    for d in [&tmp, &guest, &tail] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(tmp.join("mzdd.log"), b"ok\n").unwrap();

    let sources = LogBundleSources {
        tmp_dir: tmp,
        guest_logs_dir: guest,
        shutdown_tail_dir: tail,
        run_live_commands: true,
        cmd_timeout: Duration::from_secs(2),
        ..LogBundleSources::default()
    };

    let cancel = AtomicBool::new(true);
    let t0 = Instant::now();
    let res = build_ram_log_bundle_cancelable(&sources, &cancel);
    assert!(matches!(res, Err(LogBundleError::Cancelled)));
    assert!(t0.elapsed() < Duration::from_millis(50));

    let not_cancelled = AtomicBool::new(false);
    let sources_no_cmds = LogBundleSources {
        run_live_commands: false,
        ..sources
    };
    let ok = build_ram_log_bundle_cancelable(&sources_no_cmds, &not_cancelled).unwrap();
    assert!(!ok.gz_bytes.is_empty());
}

#[test]
fn p1_2_resolve_trusted_helper_path_handles_mzd_wifi_ap_symlink_and_rejects_unsafe() {
    let td = TempDir::new("helper-sym");
    let etc_init = td.path().join("etc/mzd/init");
    let usr_sbin = td.path().join("usr/sbin");
    fs::create_dir_all(&etc_init).unwrap();
    fs::create_dir_all(&usr_sbin).unwrap();
    fs::set_permissions(&etc_init, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&usr_sbin, fs::Permissions::from_mode(0o755)).unwrap();

    let script = etc_init.join("mzd-wifi-ap.sh");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    // Matches exact mzd-kit packaging: /usr/sbin/mzd-wifi-ap -> ../../etc/mzd/init/mzd-wifi-ap.sh
    let link = usr_sbin.join("mzd-wifi-ap");
    symlink("../../etc/mzd/init/mzd-wifi-ap.sh", &link).unwrap();

    let resolved = resolve_trusted_helper_path(&link).expect("trusted relative symlink resolves");
    assert_eq!(resolved, fs::canonicalize(&script).unwrap());

    // Direct non-symlink 0755 helper also resolves cleanly.
    assert_eq!(resolve_trusted_helper_path(&script), Some(script.clone()));

    // Group- or world-writable target MUST fail closed.
    fs::set_permissions(&script, fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(resolve_trusted_helper_path(&link), None);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    // Non-executable target MUST fail closed.
    let non_exec = etc_init.join("not-exec.sh");
    fs::write(&non_exec, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(resolve_trusted_helper_path(&non_exec), None);

    // Target inside a world-writable parent directory MUST fail closed.
    let world_dir = td.path().join("world");
    fs::create_dir_all(&world_dir).unwrap();
    fs::set_permissions(&world_dir, fs::Permissions::from_mode(0o777)).unwrap();
    let world_script = world_dir.join("evil.sh");
    fs::write(&world_script, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&world_script, fs::Permissions::from_mode(0o755)).unwrap();
    let bad_link = usr_sbin.join("bad-helper");
    symlink(&world_script, &bad_link).unwrap();
    assert_eq!(resolve_trusted_helper_path(&bad_link), None);
}

#[test]
fn p1_3_ssh_auth_cli_flags_ephemeral_broker_and_sshd_config_rendering() {
    // 1. CLI flag parsing: explicit --state-dir, --no-state-dir, --sock, legacy 4-arg, invalid rel.
    let args_state: Vec<String> = [
        "--state-dir",
        "/var/lib/mzd/guest/default",
        "--sock",
        "/run/greenlight/ssh-auth.sock",
        "root",
        "ssh-ed25519",
        "AAAA",
        "SHA256:abc",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let inv = parse_ssh_auth_cli_args(&args_state).expect("parse --state-dir + --sock");
    assert_eq!(
        inv.state_dir,
        Some(PathBuf::from("/var/lib/mzd/guest/default"))
    );
    assert_eq!(
        inv.sock_path,
        PathBuf::from("/run/greenlight/ssh-auth.sock")
    );
    assert_eq!(inv.user, "root");

    let args_eph: Vec<String> = [
        "--no-state-dir",
        "--sock",
        "/run/custom/auth.sock",
        "root",
        "ssh-ed25519",
        "AAAA",
        "SHA256:abc",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let inv_eph = parse_ssh_auth_cli_args(&args_eph).expect("parse --no-state-dir");
    assert_eq!(inv_eph.state_dir, None);
    assert_eq!(inv_eph.sock_path, PathBuf::from("/run/custom/auth.sock"));

    let args_rel: Vec<String> = [
        "--state-dir",
        "relative/dir",
        "root",
        "ssh-ed25519",
        "AAAA",
        "SHA256:abc",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert!(parse_ssh_auth_cli_args(&args_rel).is_none());

    // 2. render_sshd_config_with_auth renders explicit flags cleanly.
    let lookup_state = SshAuthLookupMode::StateDir(PathBuf::from("/var/lib/mzd/guest/default"));
    let conf_state = render_sshd_config_with_auth(
        Ipv4Addr::new(192, 168, 1, 50),
        22,
        Path::new("/run/greenlight/ssh/host"),
        Path::new("/run/greenlight/ssh/authorized_keys"),
        None,
        Path::new("/run/greenlight/ssh/sshd.pid"),
        Some(SshAuthCommandConfig {
            bin: Path::new("/usr/bin/greenlightd"),
            lookup: &lookup_state,
            sock_path: Some(Path::new("/run/greenlight/ssh-auth.sock")),
        }),
    )
    .unwrap();
    assert!(conf_state.contains(
        "AuthorizedKeysCommand /usr/bin/greenlightd ssh-auth --state-dir /var/lib/mzd/guest/default --sock /run/greenlight/ssh-auth.sock %u %t %k %f\n"
    ));

    let lookup_eph = SshAuthLookupMode::EphemeralNoDisk;
    let conf_eph = render_sshd_config_with_auth(
        Ipv4Addr::new(192, 168, 1, 50),
        22,
        Path::new("/run/greenlight/ssh/host"),
        Path::new("/run/greenlight/ssh/authorized_keys"),
        None,
        Path::new("/run/greenlight/ssh/sshd.pid"),
        Some(SshAuthCommandConfig {
            bin: Path::new("/usr/bin/greenlightd"),
            lookup: &lookup_eph,
            sock_path: Some(Path::new("/run/greenlight/ssh-auth.sock")),
        }),
    )
    .unwrap();
    assert!(conf_eph.contains(
        "AuthorizedKeysCommand /usr/bin/greenlightd ssh-auth --no-state-dir --sock /run/greenlight/ssh-auth.sock %u %t %k %f\n"
    ));
}

#[test]
fn ephemeral_broker_retains_always_allow_and_trust_ca_in_session_memory() {
    // Ephemeral broker approves AlwaysAllow + TrustCa with ZERO disk writes, caches them in
    // BrokerInner for subsequent ssh/scp logins after the Authorize Window closes, and keeps
    // unrelated pre-persisted on-disk keys denied under --no-state-dir.
    let td = TempDir::new("eph-broker");
    let sock = td.path().join("ssh-auth.sock");
    let state_dir = td.path().join("persist");
    fs::create_dir_all(&state_dir).unwrap();

    let key = Ed25519SigningKey::from_seed([0x44; 32]);
    let mut blob = Vec::new();
    ssh_wire_str(&mut blob, b"ssh-ed25519");
    ssh_wire_str(&mut blob, &key.public_key().0);
    let b64 = base64_encode(&blob);
    let fp = format_ssh_sha256_fingerprint(&blob);

    // Pre-populate state_dir with this key; ephemeral evaluate_ssh_auth_opt(None) must ignore it
    // when authorize window is closed!
    let mut disk_cfg = DevSyncConfig::default();
    disk_cfg
        .ssh_authorized_keys
        .push(format!("ssh-ed25519 {b64}"));
    disk_cfg.save_to_dir(&state_dir).unwrap();

    let broker = SshAuthBroker::start(SshAuthBrokerConfig::ephemeral(&sock)).unwrap();
    assert_eq!(
        evaluate_ssh_auth_opt(
            "root",
            "ssh-ed25519",
            &b64,
            &fp,
            None,
            &sock,
            Duration::from_secs(2),
        ),
        None,
        "--no-state-dir must not read persisted keys when window is closed"
    );

    broker.open_authorize_window(Some(Duration::from_secs(30)));
    let sock_c = sock.clone();
    let b64_c = b64.clone();
    let fp_c = fp.clone();
    let h = thread::spawn(move || {
        evaluate_ssh_auth_opt(
            "root",
            "ssh-ed25519",
            &b64_c,
            &fp_c,
            None,
            &sock_c,
            Duration::from_secs(2),
        )
    });
    let prompt = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    let updated = broker
        .respond(prompt.request_id, SshAuthDecision::AlwaysAllow)
        .unwrap()
        .expect("ephemeral AlwaysAllow returns delta config");
    assert_eq!(
        updated.ssh_authorized_keys,
        vec![format!("ssh-ed25519 {b64}")]
    );
    assert_eq!(h.join().unwrap(), Some(format!("ssh-ed25519 {b64}")));

    // Immediately after AlwaysAllow closes the Authorize Window, a subsequent ssh/scp login in
    // the SAME ephemeral session succeeds in 0 ms via the broker's in-memory session cache.
    assert_eq!(broker.authorize_window_remaining(), None);
    assert_eq!(
        evaluate_ssh_auth_opt(
            "root",
            "ssh-ed25519",
            &b64,
            &fp,
            None,
            &sock,
            Duration::from_secs(2),
        ),
        Some(format!("ssh-ed25519 {b64}")),
        "subsequent login with AlwaysAllow key must succeed after window closes"
    );

    // An unrelated pre-persisted key on disk STILL stays denied in --no-state-dir ephemeral mode.
    let disk_only_key = Ed25519SigningKey::from_seed([0x45; 32]);
    let mut disk_only_blob = Vec::new();
    ssh_wire_str(&mut disk_only_blob, b"ssh-ed25519");
    ssh_wire_str(&mut disk_only_blob, &disk_only_key.public_key().0);
    let disk_only_b64 = base64_encode(&disk_only_blob);
    let disk_only_fp = format_ssh_sha256_fingerprint(&disk_only_blob);
    disk_cfg
        .ssh_authorized_keys
        .push(format!("ssh-ed25519 {disk_only_b64}"));
    disk_cfg.save_to_dir(&state_dir).unwrap();
    assert_eq!(
        evaluate_ssh_auth_opt(
            "root",
            "ssh-ed25519",
            &disk_only_b64,
            &disk_only_fp,
            None,
            &sock,
            Duration::from_secs(2),
        ),
        None,
        "unrelated pre-persisted disk key must stay denied in ephemeral mode"
    );

    // TrustCa on an OpenSSH user cert ALSO persists in RAM for the same ephemeral session,
    // allowing a second user cert signed by the same CA after the Authorize Window closes.
    let ca_key = Ed25519SigningKey::from_seed([0x55; 32]);
    let subj_a = Ed25519SigningKey::from_seed([0x56; 32]);
    let (cert_a, subj_a_blob) = build_ed25519_user_cert(&ca_key, &subj_a, "laptop-a");
    let cert_a_b64 = base64_encode(&cert_a);
    let cert_a_fp = format_ssh_sha256_fingerprint(&subj_a_blob);

    broker.open_authorize_window(Some(Duration::from_secs(30)));
    let sock_c2 = sock.clone();
    let cert_a_b64_c = cert_a_b64.clone();
    let cert_a_fp_c = cert_a_fp.clone();
    let h2 = thread::spawn(move || {
        evaluate_ssh_auth_opt(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert_a_b64_c,
            &cert_a_fp_c,
            None,
            &sock_c2,
            Duration::from_secs(2),
        )
    });
    let ca_prompt = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    let ca_updated = broker
        .respond(ca_prompt.request_id, SshAuthDecision::TrustCa)
        .unwrap()
        .expect("ephemeral TrustCa returns merged ephemeral config");
    assert_eq!(ca_updated.ssh_authorized_keys.len(), 1);
    assert_eq!(ca_updated.ssh_trusted_user_ca_keys.len(), 1);
    let ca_line_1 = h2.join().unwrap().expect("initial CA cert allowed");
    assert!(ca_line_1.starts_with("cert-authority,principals=\"root\" ssh-ed25519 "));
    assert_eq!(broker.authorize_window_remaining(), None);

    let subj_b = Ed25519SigningKey::from_seed([0x57; 32]);
    let (cert_b, subj_b_blob) = build_ed25519_user_cert(&ca_key, &subj_b, "laptop-b");
    let cert_b_b64 = base64_encode(&cert_b);
    let cert_b_fp = format_ssh_sha256_fingerprint(&subj_b_blob);
    assert_eq!(
        evaluate_ssh_auth_opt(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert_b_b64,
            &cert_b_fp,
            None,
            &sock,
            Duration::from_secs(2),
        ),
        Some(ca_line_1),
        "second cert signed by ephemeral trusted CA must succeed after window closes"
    );
}

#[test]
fn ephemeral_broker_restart_re_seeds_approved_key_and_ca_without_disk() {
    let td = TempDir::new("eph-seed");
    let sock = td.path().join("ssh-auth.sock");

    let key = Ed25519SigningKey::from_seed([0x61; 32]);
    let mut blob = Vec::new();
    ssh_wire_str(&mut blob, b"ssh-ed25519");
    ssh_wire_str(&mut blob, &key.public_key().0);
    let b64 = base64_encode(&blob);
    let fp = format_ssh_sha256_fingerprint(&blob);

    let ca_key = Ed25519SigningKey::from_seed([0x62; 32]);
    let mut ca_blob = Vec::new();
    ssh_wire_str(&mut ca_blob, b"ssh-ed25519");
    ssh_wire_str(&mut ca_blob, &ca_key.public_key().0);
    let ca_b64 = base64_encode(&ca_blob);

    let subj = Ed25519SigningKey::from_seed([0x63; 32]);
    let (cert, subj_blob) = build_ed25519_user_cert(&ca_key, &subj, "laptop-seed");
    let cert_b64 = base64_encode(&cert);
    let cert_fp = format_ssh_sha256_fingerprint(&subj_blob);

    let mut seed = DevSyncConfig::default();
    seed.ssh_authorized_keys.push(format!("ssh-ed25519 {b64}"));
    seed.ssh_trusted_user_ca_keys
        .push(format!("ssh-ed25519 {ca_b64}"));
    let restarted = SshAuthBroker::start(
        SshAuthBrokerConfig::ephemeral(&sock).with_initial_ephemeral_cfg(seed),
    )
    .unwrap();
    assert_eq!(
        evaluate_ssh_auth_opt(
            "root",
            "ssh-ed25519",
            &b64,
            &fp,
            None,
            &sock,
            Duration::from_secs(2),
        ),
        Some(format!("ssh-ed25519 {b64}"))
    );
    let ca_line = evaluate_ssh_auth_opt(
        "root",
        "ssh-ed25519-cert-v01@openssh.com",
        &cert_b64,
        &cert_fp,
        None,
        &sock,
        Duration::from_secs(2),
    )
    .expect("seeded ephemeral CA must authorize cert after restart");
    assert!(ca_line.starts_with("cert-authority,principals=\"root\" ssh-ed25519 "));
    drop(restarted);
}
