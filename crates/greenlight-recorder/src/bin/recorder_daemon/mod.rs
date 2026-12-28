//! Linux flight-recorder daemon entrypoint, socket ingest loop, and bounded subprocess runner.

mod collectors;
mod incidents;
mod storage;

use collectors::{spawn_kmsg_thread, spawn_telemetry_thread};
use greenlight_recorder::{FLIGHTREC_SOCK_PATH, FlightRecord, H264_RING_SHM_PATH, mono_us};
use incidents::{FinalizeJob, PendingIncident, sanitize_reason, spawn_incident_worker};
use std::collections::VecDeque;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::net::UdpSocket;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use storage::{
    ActiveSession, RAM_RECORDER_ROOT, mount_recorder_root, open_session_at_root,
    open_session_with_fallback,
};

const MAX_RING_EVENTS: usize = 16_000;
const AUTO_COOLDOWN_SECS: u64 = 60;
const POST_TRIGGER_SECS: u64 = 4;
const MAX_CMD_STDOUT_BYTES: usize = 256 * 1024;

static STOP_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    STOP_FLAG.store(true, Ordering::SeqCst);
}

/// Exponential bounded backoff (`1s -> 2s -> 4s -> 8s -> 15s` cap) preventing tight crash/retry loops (#44).
struct BoundedBackoff {
    current: Duration,
    initial: Duration,
    max: Duration,
    healthy_reset: Duration,
}

impl BoundedBackoff {
    fn new() -> Self {
        Self {
            current: Duration::from_secs(1),
            initial: Duration::from_secs(1),
            max: Duration::from_secs(15),
            healthy_reset: Duration::from_secs(30),
        }
    }

    fn next_delay(&mut self) -> Duration {
        let d = self.current;
        self.current = self.current.saturating_mul(2).min(self.max);
        d
    }

    fn maybe_reset_after(&mut self, healthy_elapsed: Duration) {
        if healthy_elapsed >= self.healthy_reset {
            self.current = self.initial;
        }
    }
}

/// Sleep in short 50 ms slices so `SIGTERM`/`SIGINT` interrupts backoff or telemetry promptly.
fn sleep_interruptible(dur: Duration) {
    let deadline = Instant::now() + dur;
    while !STOP_FLAG.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let step = (deadline - now).min(Duration::from_millis(50));
        thread::sleep(step);
    }
}

struct CmdResult {
    success: bool,
    timed_out: bool,
    stdout: Vec<u8>,
}

/// Run a short diagnostic/mount subprocess with a strict timeout, non-blocking stdout drain,
/// and guaranteed `.kill()` + `.wait()` reaping (zero zombies, zero pipe-buffer deadlocks).
fn run_cmd_bounded(prog: &str, args: &[&str], timeout: Duration) -> io::Result<CmdResult> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let mut stdout = child.stdout.take();
    if let Some(ref s) = stdout {
        // SAFETY: `s.as_raw_fd()` is a live pipe FD owned by `stdout`.
        unsafe {
            let fd = s.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
    }

    let mut out = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut drain_stdout = |stdout: &mut Option<std::process::ChildStdout>, out: &mut Vec<u8>| {
        let Some(pipe) = stdout.as_mut() else {
            return;
        };
        loop {
            match pipe.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    if out.len() < MAX_CMD_STDOUT_BYTES {
                        let keep = (MAX_CMD_STDOUT_BYTES - out.len()).min(n);
                        out.extend_from_slice(&tmp[..keep]);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    };

    let deadline = Instant::now() + timeout;
    loop {
        drain_stdout(&mut stdout, &mut out);
        match child.try_wait()? {
            Some(status) => {
                drain_stdout(&mut stdout, &mut out);
                return Ok(CmdResult {
                    success: status.success(),
                    timed_out: false,
                    stdout: out,
                });
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                drain_stdout(&mut stdout, &mut out);
                return Ok(CmdResult {
                    success: false,
                    timed_out: true,
                    stdout: out,
                });
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn bind_flightrec_socket_with_backoff(
    path: &str,
    backoff: &mut BoundedBackoff,
) -> Option<UnixDatagram> {
    while !STOP_FLAG.load(Ordering::Relaxed) {
        if let Some(parent) = Path::new(path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(path);
        match UnixDatagram::bind(path) {
            Ok(sock) => {
                let _ = sock.set_read_timeout(Some(Duration::from_millis(50)));
                // SAFETY: `sock.as_raw_fd()` is a live socket FD and `sz` is a valid `c_int`.
                unsafe {
                    let sz: libc::c_int = 2 * 1024 * 1024;
                    libc::setsockopt(
                        sock.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_RCVBUF,
                        &sz as *const _ as *const libc::c_void,
                        std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                    );
                }
                return Some(sock);
            }
            Err(e) => {
                let delay = backoff.next_delay();
                eprintln!(
                    "GLREC_SOCK_BIND_RETRY: path={path} err={e} backoff_ms={}",
                    delay.as_millis()
                );
                sleep_interruptible(delay);
            }
        }
    }
    None
}

fn open_initial_session(ram_root: &Path, backoff: &mut BoundedBackoff) -> Option<ActiveSession> {
    loop {
        if STOP_FLAG.load(Ordering::Relaxed) {
            return None;
        }
        let (preferred_root, on_removable) = mount_recorder_root();
        match open_session_with_fallback(&preferred_root, on_removable, ram_root) {
            Ok(s) => return Some(s),
            Err(e) => {
                let delay = backoff.next_delay();
                eprintln!(
                    "GLREC_SESSION_OPEN_RETRY: err={e} backoff_ms={}",
                    delay.as_millis()
                );
                sleep_interruptible(delay);
            }
        }
    }
}

fn write_session_metadata(session: &ActiveSession) {
    let uname = run_cmd_bounded("/bin/uname", &["-a"], Duration::from_secs(1))
        .ok()
        .filter(|r| r.success)
        .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
        .unwrap_or_default();
    let meta = serde_json::json!({
        "boot_id": session.boot_id,
        "uname": uname,
        "removable_storage": session.on_removable,
        "storage_root": session.root_dir.to_string_lossy(),
        "started_mono_us": mono_us(),
    });
    let _ = fs::write(
        session.session_dir.join("session.json"),
        serde_json::to_string_pretty(&meta).unwrap_or_default(),
    );
}

struct IngestController {
    session: ActiveSession,
    ram_root: PathBuf,
    ring: VecDeque<(u64, Arc<[u8]>)>,
    last_sync: Instant,
    // Option<Instant> avoids `Instant::now() - Duration` panic on cold boot (< 60 s uptime).
    last_auto_incident: Option<Instant>,
    pending_inc: Option<PendingIncident>,
    incident_seq: u32,
    consecutive_write_errs: u32,
    collector_host: Option<String>,
    udp_mirror: Option<UdpSocket>,
    udp_target: Option<String>,
}

impl IngestController {
    fn new(session: ActiveSession, ram_root: PathBuf, collector_host: Option<String>) -> Self {
        let udp_mirror = collector_host.as_ref().and_then(|_| {
            let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
            let _ = sock.set_nonblocking(true);
            Some(sock)
        });
        let udp_target = collector_host.as_ref().map(|h| format!("{h}:5514"));
        Self {
            session,
            ram_root,
            ring: VecDeque::with_capacity(MAX_RING_EVENTS),
            last_sync: Instant::now(),
            last_auto_incident: None,
            pending_inc: None,
            incident_seq: 0,
            consecutive_write_errs: 0,
            collector_host,
            udp_mirror,
            udp_target,
        }
    }

    fn ingest_line(&mut self, raw: &[u8]) {
        if let (Some(u), Some(target)) = (self.udp_mirror.as_ref(), self.udp_target.as_deref()) {
            let _ = u.send_to(raw, target);
        }
        if self.session.writer.push_raw_line(raw).is_err() {
            self.consecutive_write_errs = self.consecutive_write_errs.saturating_add(1);
        } else {
            self.consecutive_write_errs = 0;
        }
        let parsed = serde_json::from_slice::<FlightRecord>(raw).ok();
        let ts = parsed.as_ref().map(|r| r.ts_us).unwrap_or_else(mono_us);
        if self.ring.len() >= MAX_RING_EVENTS {
            self.ring.pop_front();
        }
        self.ring.push_back((ts, Arc::<[u8]>::from(raw)));

        if let Some(rec) = parsed
            && let Some((reason, bypass)) = rec.anomaly_trigger()
        {
            self.handle_anomaly_trigger(ts, reason, bypass);
        }
    }

    fn handle_anomaly_trigger(&mut self, ts: u64, reason: String, bypass: bool) {
        let can_start = self.pending_inc.is_none()
            && (bypass
                || self
                    .last_auto_incident
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(AUTO_COOLDOWN_SECS)));
        if can_start {
            if !bypass {
                self.last_auto_incident = Some(Instant::now());
            }
            self.incident_seq += 1;
            let id = format!(
                "{}-inc{:03}-{}",
                self.session.boot_id,
                self.incident_seq,
                sanitize_reason(&reason)
            );
            eprintln!("GLREC_INCIDENT_TRIGGER: id={id} reason={reason} manual={bypass}");
            self.pending_inc = Some(PendingIncident {
                id,
                reason,
                manual: bypass,
                trigger_ts_us: ts,
                finalize_at: Instant::now() + Duration::from_secs(POST_TRIGGER_SECS),
            });
        } else if bypass
            && let Some(ref mut cur) = self.pending_inc
            && !cur.manual
        {
            // Upgrade an in-flight auto-incident to the user's manual bookmark so it is never lost!
            cur.manual = true;
            cur.reason = reason.clone();
            cur.id = format!(
                "{}-inc{:03}-{}",
                self.session.boot_id,
                self.incident_seq,
                sanitize_reason(&reason)
            );
            cur.finalize_at = Instant::now() + Duration::from_secs(POST_TRIGGER_SECS);
            eprintln!(
                "GLREC_INCIDENT_UPGRADED_MANUAL: id={} reason={reason}",
                cur.id
            );
        }
    }

    fn periodic_flush_and_fallback(&mut self) {
        if self.last_sync.elapsed() >= Duration::from_secs(2) {
            if self.session.writer.flush_block().is_err()
                || self.session.writer.inner_mut().sync_data().is_err()
            {
                self.consecutive_write_errs = self.consecutive_write_errs.saturating_add(1);
            } else {
                self.consecutive_write_errs = 0;
            }
            self.last_sync = Instant::now();
        }

        if self.consecutive_write_errs >= 5 && self.session.on_removable {
            eprintln!(
                "GLREC_STORAGE_IO_FALLBACK_RAM: errs={} switching to {}",
                self.consecutive_write_errs,
                self.ram_root.display()
            );
            if let Ok(ram_sess) = open_session_at_root(&self.ram_root, false) {
                self.session = ram_sess;
                self.consecutive_write_errs = 0;
            }
        }
    }

    fn offload_ready_incident(&mut self, finalize_tx: &SyncSender<FinalizeJob>) {
        let ready = self
            .pending_inc
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.finalize_at);
        if ready && let Some(inc) = self.pending_inc.take() {
            let window_start = inc.trigger_ts_us.saturating_sub(35_000_000);
            let events: Vec<Arc<[u8]>> = self
                .ring
                .iter()
                .filter(|(ets, _)| *ets >= window_start)
                .map(|(_, line)| Arc::clone(line))
                .collect();
            let job = FinalizeJob {
                id: inc.id.clone(),
                boot_id: self.session.boot_id.clone(),
                reason: inc.reason,
                manual: inc.manual,
                trigger_ts_us: inc.trigger_ts_us,
                incidents_dir: self.session.incidents_dir.clone(),
                ring_shm_path: PathBuf::from(H264_RING_SHM_PATH),
                collector_host: self.collector_host.clone(),
                capture_sys_snapshot: true,
                events,
            };
            if let Err(TrySendError::Full(_)) = finalize_tx.try_send(job) {
                eprintln!("GLREC_INCIDENT_QUEUE_FULL: dropped {}", inc.id);
            }
        }
    }
}

pub fn run() {
    // SAFETY: registering an async-signal-safe atomic flag handler and lowering process niceness.
    unsafe {
        // Run at low priority so 60 fps display/VPU/Wi-Fi/touch hot paths are NEVER perturbed.
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }

    let mut backoff = BoundedBackoff::new();
    let Some(sock) = bind_flightrec_socket_with_backoff(FLIGHTREC_SOCK_PATH, &mut backoff) else {
        eprintln!("GREENLIGHT_RECORDER_STOPPED_CLEANLY");
        return;
    };

    let ram_root = PathBuf::from(RAM_RECORDER_ROOT);
    let Some(session) = open_initial_session(&ram_root, &mut backoff) else {
        eprintln!("GREENLIGHT_RECORDER_STOPPED_CLEANLY");
        return;
    };
    let started_healthy_at = Instant::now();
    write_session_metadata(&session);

    let collector_host: Option<String> = std::env::var("GL_COLLECTOR_HOST")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let internal_q: Arc<Mutex<VecDeque<Vec<u8>>>> =
        Arc::new(Mutex::new(VecDeque::with_capacity(256)));
    let kmsg_handle = spawn_kmsg_thread(Arc::clone(&internal_q));
    let telem_handle = spawn_telemetry_thread(Arc::clone(&internal_q));
    let (finalize_tx, finalize_worker) = spawn_incident_worker();

    eprintln!(
        "GREENLIGHT_RECORDER_READY: sock={} dir={} removable={} collector={}",
        FLIGHTREC_SOCK_PATH,
        session.session_dir.display(),
        session.on_removable,
        collector_host.as_deref().unwrap_or("disabled")
    );

    let mut ctrl = IngestController::new(session, ram_root, collector_host);
    let mut rx_buf = [0u8; 8192];

    while !STOP_FLAG.load(Ordering::Relaxed) {
        backoff.maybe_reset_after(started_healthy_at.elapsed());

        // 1. Drain Unix datagram socket events
        let mut drained = 0usize;
        while drained < 256 {
            match sock.recv(&mut rx_buf) {
                Ok(n) if n > 0 => {
                    ctrl.ingest_line(&rx_buf[..n]);
                    drained += 1;
                }
                _ => break,
            }
        }

        // 2. Drain internal kmsg + 1 Hz telemetry queue
        if let Ok(mut q) = internal_q.lock() {
            while let Some(line) = q.pop_front() {
                ctrl.ingest_line(&line);
            }
        }

        // 3. Periodic power-loss-safe block flush + fdatasync every 2s (with RAM fallback on I/O fail)
        ctrl.periodic_flush_and_fallback();

        // 4. Offload any ready incident to the single background worker thread!
        ctrl.offload_ready_incident(&finalize_tx);
    }

    // Flush and durably sync the main session `.glrec` FIRST (<5ms) on SIGTERM / ACC_OFF
    // before joining background threads so the 3s powerdown window never drops the final block
    // and leaves zero detached threads or zombie children!
    let _ = ctrl.session.writer.flush_block();
    let _ = ctrl.session.writer.inner_mut().sync_all();
    drop(finalize_tx);
    let _ = kmsg_handle.join();
    let _ = telem_handle.join();
    let _ = finalize_worker.join();
    let _ = fs::remove_file(FLIGHTREC_SOCK_PATH);
    eprintln!("GREENLIGHT_RECORDER_STOPPED_CLEANLY");
}

#[cfg(test)]
mod tests;
