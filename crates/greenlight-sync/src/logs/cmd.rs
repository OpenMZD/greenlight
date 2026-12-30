// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded child subprocess runner for live diagnostic snapshots (`dmesg`, `mzdctl`) with
//! guaranteed RAII kill-and-reap on timeout or early return.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct SnapshotChildGuard {
    child: Option<Child>,
}

impl SnapshotChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for SnapshotChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

pub(super) fn run_bounded_cmd(
    prog: &str,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn failed: {e}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing stdout pipe".to_string())?;
    let reader_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(max_bytes as u64).read_to_end(&mut buf);
        buf
    });

    let mut guard = SnapshotChildGuard::new(child);
    let start = Instant::now();
    let timed_out = loop {
        let child_ref = guard.child.as_mut().expect("child present");
        match child_ref.try_wait() {
            Ok(Some(_)) => {
                let _ = guard.child.take();
                break false;
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    guard.kill_and_wait();
                    break true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                guard.kill_and_wait();
                let _ = reader_handle.join();
                return Err(format!("wait failed: {e}"));
            }
        }
    };

    let buf = reader_handle.join().unwrap_or_default();
    if timed_out {
        return Err(format!("timed out after {} ms", timeout.as_millis()));
    }
    Ok(buf)
}
