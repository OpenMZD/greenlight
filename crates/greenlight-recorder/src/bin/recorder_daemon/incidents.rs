//! Background incident finalization worker, system snapshot capture, H.264 ring dump, and bench push.

use super::storage::{INCIDENTS_QUOTA_BYTES, prune_oldest_dirs};
use super::{STOP_FLAG, run_cmd_bounded};
use greenlight_recorder::{
    GlrecWriter, H264_RING_HEADER_BYTES, H264_RING_TOTAL_BYTES, h264_ring_snapshot_read_len,
    mono_us, write_h264_ring_snapshot,
};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FINALIZE_QUEUE_DEPTH: usize = 4;

pub(super) struct PendingIncident {
    pub(super) id: String,
    pub(super) reason: String,
    pub(super) manual: bool,
    pub(super) trigger_ts_us: u64,
    pub(super) finalize_at: Instant,
}

pub(super) struct FinalizeJob {
    pub(super) id: String,
    pub(super) boot_id: String,
    pub(super) reason: String,
    pub(super) manual: bool,
    pub(super) trigger_ts_us: u64,
    pub(super) incidents_dir: PathBuf,
    pub(super) ring_shm_path: PathBuf,
    pub(super) collector_host: Option<String>,
    pub(super) capture_sys_snapshot: bool,
    pub(super) events: Vec<Arc<[u8]>>,
}

pub(super) fn sanitize_reason(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(36)
        .collect();
    if out.is_empty() { "mark".into() } else { out }
}

fn capture_system_snapshot() -> String {
    let mut out = String::with_capacity(16 * 1024);
    let add = |out: &mut String, title: &str, body: String| {
        out.push_str("=== ");
        out.push_str(title);
        out.push_str(" ===\n");
        out.push_str(&body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
    };
    let run = |prog: &str, args: &[&str]| -> String {
        match run_cmd_bounded(prog, args, Duration::from_secs(2)) {
            Ok(res) if !res.timed_out => String::from_utf8_lossy(&res.stdout).into_owned(),
            Ok(_) => format!("err: timeout ({prog})\n"),
            Err(e) => format!("err: {e}\n"),
        }
    };
    let readf = |p: &str| fs::read_to_string(p).unwrap_or_else(|e| format!("err: {e}\n"));

    add(&mut out, "MONO_US", format!("{}\n", mono_us()));
    add(&mut out, "UPTIME", readf("/proc/uptime"));
    add(
        &mut out,
        "MEMINFO",
        readf("/proc/meminfo")
            .lines()
            .take(12)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    add(&mut out, "IMX_UART", readf("/proc/tty/driver/IMX-uart"));
    add(&mut out, "INTERRUPTS", readf("/proc/interrupts"));
    add(
        &mut out,
        "VIFS_STATE",
        readf("/sys/kernel/debug/ieee80211/phy0/wlcore/vifs_state"),
    );
    add(
        &mut out,
        "SLEEP_AUTH",
        readf("/sys/kernel/debug/ieee80211/phy0/wlcore/sleep_auth"),
    );
    add(
        &mut out,
        "BT_COEX",
        readf("/sys/bus/platform/devices/wl12xx.0.auto/bt_coex_state"),
    );
    add(
        &mut out,
        "IW_STATION",
        run("/usr/bin/iw", &["dev", "wlan0", "station", "dump"]),
    );
    add(&mut out, "TCP6", readf("/proc/net/tcp6"));
    add(&mut out, "PS", run("/bin/ps", &["w"]));
    add(&mut out, "DMESG_TAIL", {
        let d = run("/bin/dmesg", &[]);
        let lines: Vec<&str> = d.lines().collect();
        let start = lines.len().saturating_sub(80);
        lines[start..].join("\n")
    });
    out
}

fn snapshot_h264_ring_to_file_from(src: &Path, dst: &Path) -> Option<(usize, usize)> {
    let mut f = File::open(src).ok()?;
    let md = f.metadata().ok()?;
    let file_len = (md.len() as usize).min(H264_RING_TOTAL_BYTES);
    if file_len < H264_RING_HEADER_BYTES + 24 {
        return None;
    }
    // Read only the 4 KiB header first so unwrapped rings allocate only active bytes
    // (`4 KiB + write_pos`) instead of blindly allocating the full 16 MiB ring.
    let mut hdr = [0u8; H264_RING_HEADER_BYTES];
    f.read_exact(&mut hdr).ok()?;
    let read_len = h264_ring_snapshot_read_len(&hdr, file_len)?;
    let mut buf = vec![0u8; read_len];
    buf[..H264_RING_HEADER_BYTES].copy_from_slice(&hdr);
    f.read_exact(&mut buf[H264_RING_HEADER_BYTES..]).ok()?;

    // Stream directly from `&buf` into a buffered writer with ZERO per-frame cloning
    // (eliminating the ~32 MiB double-copy RAM spike on 1 GiB CMU).
    let out_f = File::create(dst).ok()?;
    let mut bw = BufWriter::with_capacity(64 * 1024, out_f);
    match write_h264_ring_snapshot(&buf, &mut bw) {
        Ok(Some(stats)) => {
            if let Ok(inner) = bw.into_inner() {
                let _ = inner.sync_data();
            }
            Some(stats)
        }
        _ => {
            drop(bw);
            let _ = fs::remove_file(dst);
            None
        }
    }
}

fn finalize_incident_job(job: FinalizeJob) {
    let inc_dir = job.incidents_dir.join(&job.id);
    let _ = fs::create_dir_all(&inc_dir);

    let ev_count = job.events.len();
    if let Ok(f) = File::create(inc_dir.join("events.glrec")) {
        let mut iw = GlrecWriter::new(f);
        for line in &job.events {
            let _ = iw.push_raw_line(line);
        }
        if let Ok(f2) = iw.into_inner() {
            let _ = f2.sync_data();
        }
    }

    // Snapshot rolling H.264 bitstream ring -> video.glvid (single buffer, bounded 20-30s clip)
    let vid_info =
        snapshot_h264_ring_to_file_from(&job.ring_shm_path, &inc_dir.join("video.glvid"));

    // Point-in-time hardware/kernel snapshot (runs on worker thread, never blocks ingest loop;
    // skipped during SIGTERM/ACC_OFF shutdown so we stay well inside the 3s powerdown window)
    if job.capture_sys_snapshot && !STOP_FLAG.load(Ordering::Relaxed) {
        let snap = capture_system_snapshot();
        let _ = fs::write(inc_dir.join("snapshot.txt"), snap);
    }

    let inc_meta = serde_json::json!({
        "id": job.id,
        "boot_id": job.boot_id,
        "reason": job.reason,
        "manual": job.manual,
        "trigger_ts_us": job.trigger_ts_us,
        "events_captured": ev_count,
        "video_frames": vid_info.map(|v| v.0).unwrap_or(0),
        "video_bytes": vid_info.map(|v| v.1).unwrap_or(0),
    });
    let _ = fs::write(
        inc_dir.join("incident.json"),
        serde_json::to_string_pretty(&inc_meta).unwrap_or_default(),
    );
    eprintln!(
        "GLREC_INCIDENT_SAVED: {} events={} video_frames={}",
        inc_dir.display(),
        ev_count,
        vid_info.map(|v| v.0).unwrap_or(0)
    );

    prune_oldest_dirs(&job.incidents_dir, INCIDENTS_QUOTA_BYTES, Some(&job.id));

    // Async mirror incident bundle to optional bench collector if configured and reachable
    if let Some(ch) = job.collector_host {
        let idir = inc_dir.clone();
        let iid = job.id.clone();
        thread::spawn(move || push_incident_to_bench(&ch, &idir, &iid));
    }
}

pub(super) fn spawn_incident_worker() -> (SyncSender<FinalizeJob>, JoinHandle<()>) {
    let (tx, rx) = mpsc::sync_channel::<FinalizeJob>(FINALIZE_QUEUE_DEPTH);
    let handle = thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            finalize_incident_job(job);
        }
    });
    (tx, handle)
}

/// Push a finalized incident folder to an optional bench collector (`<host>:5515` TCP) if reachable.
/// Simple length-prefixed framing: `GLINC1\n` + `<incident_id>\n` + repeated (`<filename>\n<u64_le_len><bytes>`) + `END\n`.
fn push_incident_to_bench(collector_host: &str, incident_dir: &Path, incident_id: &str) {
    let addr = format!("{collector_host}:5515");
    let Ok(addr_parsed) = addr.parse() else {
        return;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr_parsed, Duration::from_millis(800))
    else {
        return;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    if stream
        .write_all(format!("GLINC1\n{incident_id}\n").as_bytes())
        .is_err()
    {
        return;
    }
    for name in [
        "incident.json",
        "events.glrec",
        "snapshot.txt",
        "video.glvid",
    ] {
        let p = incident_dir.join(name);
        if let Ok(bytes) = fs::read(&p) {
            if stream.write_all(format!("{name}\n").as_bytes()).is_err() {
                return;
            }
            if stream
                .write_all(&(bytes.len() as u64).to_le_bytes())
                .is_err()
            {
                return;
            }
            if stream.write_all(&bytes).is_err() {
                return;
            }
        }
    }
    let _ = stream.write_all(b"END\n");
    let _ = stream.flush();
}
