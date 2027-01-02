// SPDX-License-Identifier: GPL-3.0-or-later
//! Subprocess integration test for `greenlightd ssh-auth` (`AuthorizedKeysCommand` fast path).

use greenlight_sync::{
    SshAuthBroker, SshAuthBrokerConfig, SshAuthDecision, authorized_keys_path, base64_encode,
    format_ssh_sha256_fingerprint,
};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("gl-ssh-auth-cli-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ed25519_wire_pubkey(seed: u8) -> Vec<u8> {
    let kt = b"ssh-ed25519";
    let mut out = Vec::new();
    out.extend_from_slice(&(kt.len() as u32).to_be_bytes());
    out.extend_from_slice(kt);
    out.extend_from_slice(&32u32.to_be_bytes());
    out.extend_from_slice(&[seed; 32]);
    out
}

#[test]
fn greenlightd_ssh_auth_cli_handles_allow_deny_bad_args_and_unknown_usage() {
    let bin = env!("CARGO_BIN_EXE_greenlightd");
    let td = TempDir::new("cli");
    let sock = td.path().join("run/ssh-auth.sock");
    let auth_keys = authorized_keys_path(&td.path().join("state"));

    // 1. Unknown top-level invocation fails loudly with exit code 2.
    let bad_cmd = Command::new(bin).arg("--not-a-flag").output().unwrap();
    assert_eq!(bad_cmd.status.code(), Some(2));

    // 2. Malformed `ssh-auth` argv fails closed (exit 0, empty stdout so OpenSSH denies cleanly).
    let bad_ssh = Command::new(bin)
        .args(["ssh-auth", "--sock", "relative/sock", "root"])
        .output()
        .unwrap();
    assert_eq!(bad_ssh.status.code(), Some(0));
    assert!(bad_ssh.stdout.is_empty());

    // 3. Unreachable broker socket fails closed (exit 0, empty stdout).
    let wire = ed25519_wire_pubkey(0x5A);
    let b64 = base64_encode(&wire);
    let fp = format_ssh_sha256_fingerprint(&wire);
    let no_broker = Command::new(bin)
        .args(["ssh-auth", "--sock"])
        .arg(&sock)
        .args(["root", "ssh-ed25519", &b64, &fp])
        .output()
        .unwrap();
    assert_eq!(no_broker.status.code(), Some(0));
    assert!(no_broker.stdout.is_empty());

    // 4. Live broker AllowOnce prints exact validated OpenSSH authorized_keys line and exits 0.
    let broker = SshAuthBroker::start(SshAuthBrokerConfig::new(&sock, &auth_keys)).unwrap();
    broker.open_authorize_window(Some(Duration::from_secs(30)));

    let (bin_s, sock_s, b64_s, fp_s) = (bin.to_string(), sock.clone(), b64.clone(), fp.clone());
    let allow_child = thread::spawn(move || {
        Command::new(&bin_s)
            .args(["ssh-auth", "--sock"])
            .arg(&sock_s)
            .args(["root", "ssh-ed25519", &b64_s, &fp_s])
            .output()
            .unwrap()
    });
    let prompt = broker.recv_prompt_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(prompt.fingerprint, fp);
    broker
        .respond(prompt.request_id, SshAuthDecision::AllowOnce)
        .unwrap();
    let out_allow = allow_child.join().unwrap();
    assert_eq!(out_allow.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out_allow.stdout).unwrap().trim(),
        format!("ssh-ed25519 {b64}")
    );

    // 5. Explicit Deny on a fresh key prints empty stdout and exits 0.
    let wire_b = ed25519_wire_pubkey(0x5B);
    let b64_b = base64_encode(&wire_b);
    let fp_b = format_ssh_sha256_fingerprint(&wire_b);
    let (bin_s, sock_s, b64_bs, fp_bs) = (bin.to_string(), sock.clone(), b64_b, fp_b.clone());
    let deny_child = thread::spawn(move || {
        Command::new(&bin_s)
            .args(["ssh-auth", "--sock"])
            .arg(&sock_s)
            .args(["root", "ssh-ed25519", &b64_bs, &fp_bs])
            .output()
            .unwrap()
    });
    let prompt_b = broker.recv_prompt_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(prompt_b.fingerprint, fp_b);
    broker
        .respond(prompt_b.request_id, SshAuthDecision::Deny)
        .unwrap();
    let out_deny = deny_child.join().unwrap();
    assert_eq!(out_deny.status.code(), Some(0));
    assert!(out_deny.stdout.is_empty());
}
