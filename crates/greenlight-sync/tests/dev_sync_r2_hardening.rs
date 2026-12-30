// SPDX-License-Identifier: GPL-3.0-or-later
//! Targeted regression tests for cancelable RAM log bundling, symlink-safe `mzd-wifi-ap` helper
//! resolution, native OpenSSH `authorized_keys` broker persistence, and `sshd_config` / `ssh-auth`
//! CLI flags.

use greenlight_sync::{
    DEFAULT_SSH_AUTH_SOCK_PATH, Ed25519SigningKey, LogBundleError, LogBundleSources, SshAuthBroker,
    SshAuthBrokerConfig, SshAuthCommandConfig, SshAuthDecision, base64_encode,
    build_ram_log_bundle_cancelable, count_authorized_keys_file, evaluate_ssh_auth,
    format_ssh_sha256_fingerprint, parse_ssh_auth_cli_args, render_sshd_config_with_auth,
    resolve_trusted_helper_path,
};
use std::fs;
use std::net::Ipv4Addr;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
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
fn p1_3_ssh_auth_cli_flags_and_native_authorized_keys_sshd_config_rendering() {
    // 1. CLI flag parsing: explicit --sock, default 4-arg, reject relative --sock & unknown flags.
    let args_sock: Vec<String> = [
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
    let inv = parse_ssh_auth_cli_args(&args_sock).expect("parse --sock");
    assert_eq!(
        inv.sock_path,
        PathBuf::from("/run/greenlight/ssh-auth.sock")
    );
    assert_eq!(inv.user, "root");
    assert_eq!(inv.key_type, "ssh-ed25519");

    let args_default: Vec<String> = ["root", "ssh-ed25519", "AAAA", "SHA256:abc"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let inv_def = parse_ssh_auth_cli_args(&args_default).expect("parse 4-arg default");
    assert_eq!(inv_def.sock_path, PathBuf::from(DEFAULT_SSH_AUTH_SOCK_PATH));

    let args_rel: Vec<String> = [
        "--sock",
        "relative/ssh-auth.sock",
        "root",
        "ssh-ed25519",
        "AAAA",
        "SHA256:abc",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert!(parse_ssh_auth_cli_args(&args_rel).is_none());

    let args_unknown: Vec<String> = [
        "--state-dir",
        "/var/lib/mzd/guest/default",
        "root",
        "ssh-ed25519",
        "AAAA",
        "SHA256:abc",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert!(parse_ssh_auth_cli_args(&args_unknown).is_none());

    // 2. render_sshd_config_with_auth points AuthorizedKeysFile directly at native authorized_keys,
    //    emits optional HostCertificate right after HostKey, and renders explicit --sock.
    let conf_state = render_sshd_config_with_auth(
        Ipv4Addr::UNSPECIFIED,
        22,
        Path::new("/var/lib/mzd/guest/default/ssh_host_ed25519_key"),
        Some(Path::new(
            "/var/lib/mzd/guest/default/ssh_host_ed25519_key-cert.pub",
        )),
        Path::new("/var/lib/mzd/guest/default/authorized_keys"),
        Path::new("/run/greenlight/ssh/sshd.pid"),
        Some(SshAuthCommandConfig {
            bin: Path::new("/usr/bin/greenlightd"),
            sock_path: Some(Path::new("/run/greenlight/ssh-auth.sock")),
        }),
    )
    .unwrap();
    assert!(conf_state.contains(
        "HostKey /var/lib/mzd/guest/default/ssh_host_ed25519_key\nHostCertificate /var/lib/mzd/guest/default/ssh_host_ed25519_key-cert.pub\n"
    ));
    assert!(conf_state.contains("AuthorizedKeysFile /var/lib/mzd/guest/default/authorized_keys\n"));
    assert!(conf_state.contains(
        "AuthorizedKeysCommand /usr/bin/greenlightd ssh-auth --sock /run/greenlight/ssh-auth.sock %u %t %k %f\n"
    ));
    assert!(!conf_state.contains("TrustedUserCAKeys"));
    assert!(!conf_state.contains("--state-dir"));
    assert!(!conf_state.contains("--no-state-dir"));

    let conf_eph = render_sshd_config_with_auth(
        Ipv4Addr::new(192, 168, 1, 50),
        22,
        Path::new("/run/greenlight/ssh/ssh_host_ed25519_key"),
        None,
        Path::new("/run/greenlight/ssh/authorized_keys"),
        Path::new("/run/greenlight/ssh/sshd.pid"),
        Some(SshAuthCommandConfig {
            bin: Path::new("/usr/bin/greenlightd"),
            sock_path: Some(Path::new("/run/greenlight/ssh-auth.sock")),
        }),
    )
    .unwrap();
    assert!(!conf_eph.contains("HostCertificate"));
    assert!(conf_eph.contains("AuthorizedKeysFile /run/greenlight/ssh/authorized_keys\n"));
    assert!(conf_eph.contains(
        "AuthorizedKeysCommand /usr/bin/greenlightd ssh-auth --sock /run/greenlight/ssh-auth.sock %u %t %k %f\n"
    ));
}

#[test]
fn ephemeral_authorized_keys_broker_writes_only_to_runtime_file_preserving_comments() {
    let td = TempDir::new("eph-broker");
    let sock = td.path().join("run/ssh-auth.sock");
    let runtime_auth_keys = td.path().join("run/authorized_keys");
    let state_dir = td.path().join("persist");
    fs::create_dir_all(&state_dir).unwrap();

    // Seed an existing comment line in runtime authorized_keys to prove atomic append preserves it
    fs::create_dir_all(runtime_auth_keys.parent().unwrap()).unwrap();
    fs::write(&runtime_auth_keys, "# manual comment\n").unwrap();
    fs::set_permissions(&runtime_auth_keys, fs::Permissions::from_mode(0o600)).unwrap();

    let key = Ed25519SigningKey::from_seed([0x44; 32]);
    let mut blob = Vec::new();
    ssh_wire_str(&mut blob, b"ssh-ed25519");
    ssh_wire_str(&mut blob, &key.public_key().0);
    let b64 = base64_encode(&blob);
    let fp = format_ssh_sha256_fingerprint(&blob);

    // Pre-populate state_dir with a different authorized_keys file; ephemeral broker ignores it!
    let disk_auth = state_dir.join("authorized_keys");
    fs::write(&disk_auth, format!("ssh-ed25519 {b64} disk-only\n")).unwrap();

    let broker = SshAuthBroker::start(SshAuthBrokerConfig::new(&sock, &runtime_auth_keys)).unwrap();
    assert_eq!(
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &b64,
            &fp,
            &sock,
            Duration::from_secs(2)
        ),
        None
    );

    // 1. Approve plain key -> appends strictly to runtime_auth_keys (0600), zero writes to state_dir
    broker.open_authorize_window(Some(Duration::from_secs(30)));
    let (sock_c, b64_c, fp_c) = (sock.clone(), b64.clone(), fp.clone());
    let h = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519",
            &b64_c,
            &fp_c,
            &sock_c,
            Duration::from_secs(2),
        )
    });
    let prompt = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    let saved_key = broker
        .respond(prompt.request_id, SshAuthDecision::AlwaysAllow)
        .unwrap()
        .expect("AlwaysAllow returns committed line");
    assert_eq!(saved_key, format!("ssh-ed25519 {b64}"));
    assert_eq!(h.join().unwrap(), Some(saved_key.clone()));
    assert_eq!(broker.authorize_window_remaining(), None);

    // 2. Approve OpenSSH User CA -> appends cert-authority,principals="root" line to runtime_auth_keys
    let ca_key = Ed25519SigningKey::from_seed([0x55; 32]);
    let subj_a = Ed25519SigningKey::from_seed([0x56; 32]);
    let (cert_a, subj_a_blob) = build_ed25519_user_cert(&ca_key, &subj_a, "laptop-a");
    let cert_a_b64 = base64_encode(&cert_a);
    let cert_a_fp = format_ssh_sha256_fingerprint(&subj_a_blob);

    broker.open_authorize_window(Some(Duration::from_secs(30)));
    let (sock_c2, cert_a_b64_c, cert_a_fp_c) =
        (sock.clone(), cert_a_b64.clone(), cert_a_fp.clone());
    let h2 = thread::spawn(move || {
        evaluate_ssh_auth(
            "root",
            "ssh-ed25519-cert-v01@openssh.com",
            &cert_a_b64_c,
            &cert_a_fp_c,
            &sock_c2,
            Duration::from_secs(2),
        )
    });
    let ca_prompt = broker.recv_prompt_timeout(Duration::from_secs(2)).unwrap();
    let ca_line = broker
        .respond(ca_prompt.request_id, SshAuthDecision::TrustCa)
        .unwrap()
        .expect("TrustCa returns committed cert-authority line");
    assert!(ca_line.starts_with("cert-authority,principals=\"root\" ssh-ed25519 "));
    assert_eq!(h2.join().unwrap(), Some(ca_line.clone()));

    let runtime_text = fs::read_to_string(&runtime_auth_keys).unwrap();
    assert_eq!(
        fs::metadata(&runtime_auth_keys).unwrap().mode() & 0o777,
        0o600
    );
    assert!(runtime_text.starts_with("# manual comment\n"));
    assert!(runtime_text.contains(&format!("{saved_key}\n")));
    assert!(runtime_text.contains(&format!("{ca_line}\n")));
    assert_eq!(count_authorized_keys_file(&runtime_auth_keys), 2);
    assert_eq!(
        fs::read_to_string(&disk_auth).unwrap(),
        format!("ssh-ed25519 {b64} disk-only\n"),
        "state_dir/authorized_keys must never be touched by ephemeral broker"
    );
}
