// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded child subprocess runner for live diagnostic snapshots (`dmesg`, `mzdctl`) with
//! guaranteed RAII kill-and-reap on timeout or early return.

use super::LogBundleError;
use super::bundler::LogBundleSources;
use super::privacy::scrub_public_log_bytes;
use super::tar_gz::ArchiveEntry;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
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

pub(super) enum BoundedCmdErr {
    Cancelled,
    Other(String),
}

pub(super) fn run_bounded_cmd_cancelable(
    prog: &str,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, BoundedCmdErr> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(BoundedCmdErr::Cancelled);
    }
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| BoundedCmdErr::Other(format!("spawn failed: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BoundedCmdErr::Other("missing stdout pipe".to_string()))?;
    let reader_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(max_bytes as u64).read_to_end(&mut buf);
        buf
    });

    let mut guard = SnapshotChildGuard::new(child);
    let start = Instant::now();
    let mut cancelled = false;
    let timed_out = loop {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            guard.kill_and_wait();
            cancelled = true;
            break false;
        }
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
                return Err(BoundedCmdErr::Other(format!("wait failed: {e}")));
            }
        }
    };

    let buf = reader_handle.join().unwrap_or_default();
    if cancelled {
        return Err(BoundedCmdErr::Cancelled);
    }
    if timed_out {
        return Err(BoundedCmdErr::Other(format!(
            "timed out after {} ms",
            timeout.as_millis()
        )));
    }
    Ok(buf)
}

pub(super) fn collect_live_snapshots(
    sources: &LogBundleSources,
    mtime: u64,
    entries: &mut Vec<ArchiveEntry>,
    raw_bytes: &mut usize,
    notes: &mut Vec<String>,
    cancel: Option<&AtomicBool>,
) -> Result<(), LogBundleError> {
    let cmds: &[(&str, &str, &[&str])] = &[
        ("snapshots/dmesg.txt", "dmesg", &[]),
        ("snapshots/mzdctl-diag.txt", "mzdctl", &["diag"]),
        ("snapshots/mzdctl-status.txt", "mzdctl", &["status"]),
        ("snapshots/mzdctl-bt-info.txt", "mzdctl", &["bt", "info"]),
    ];
    for &(rel_path, prog, args) in cmds {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(LogBundleError::Cancelled);
        }
        match run_bounded_cmd_cancelable(
            prog,
            args,
            sources.cmd_timeout,
            sources.per_file_tail_bytes,
            cancel,
        ) {
            Ok(out) if !out.is_empty() => {
                let scrubbed = scrub_public_log_bytes(&out, &sources.privacy);
                *raw_bytes = raw_bytes.saturating_add(scrubbed.len());
                entries.push(ArchiveEntry {
                    path: rel_path.to_string(),
                    bytes: scrubbed,
                    mtime_secs: mtime,
                    priority: 3,
                });
            }
            Ok(_) => notes.push(format!("{prog} {}: empty output", args.join(" "))),
            Err(BoundedCmdErr::Cancelled) => return Err(LogBundleError::Cancelled),
            Err(BoundedCmdErr::Other(reason)) => {
                notes.push(format!("{prog} {}: {reason}", args.join(" ")));
            }
        }
    }
    Ok(())
}
