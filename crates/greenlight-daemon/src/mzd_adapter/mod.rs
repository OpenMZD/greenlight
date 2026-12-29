// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-Overhead Layer-2 Client Adapter for `mzd-kit` (`PROTOCOL_V1.md`, Forks A/B/C).
//!
//! Consumes the three pure-binary `/run/mzd/*` endpoints owned by `mzdd`:
//! 1. `/run/mzd/state.shm`: 64-byte `MZDS` atomic seqlock (`< 50 ns`, zero syscalls at 60 Hz).
//! 2. `/run/mzd/input.sock`: 16-byte binary C-ABI touch / rotary / 18-key stream (`< 5 us`, zero JSON).
//! 3. `/run/mzd/hal.sock`: 16-byte header + LE structs + 4-byte-aligned TLVs for control & snapshots.
//!
//! Under Fork A/C:
//! - `mzdd` strictly owns `/run/mzd/healthy` (created upon `CmdGuestReady`, unlinked on drop).
//!   Guests NEVER write into `/run/mzd/`.
//! - Guests declare `HalCommand::GuestReady { caps: GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI }`
//!   on live display surfaces (`DrmKms` on Mazda Linux and `SimShm` under `mzd-vm`) to explicitly
//!   opt out of `mzdd` Reverse DRM takeover and hosted `mzd-boot usb-prompt` overlays (rendering
//!   Kodo Reverse from `camera.sock` / `camera.shm` and native Kodo USB OS modals from
//!   `EvtUsbBundleReady`); headless sessions (`--mzd-smoke` / no display) send `caps: 0` so
//!   safe-by-default cooperative DRM yield stays active.
//! - Zero `Instant - Duration` subtractions (100% safe at `CLOCK_MONOTONIC == 0.000 s` on cold boot).

mod mapping;
#[cfg(test)]
mod tests;

pub use mapping::{
    hal_command_label, kodo_stream_to_mzd, kodo_stream_to_mzd_with_latch, kodo_vol_to_mzd,
    mzd_hello_to_kodo_vehicle_state, mzd_lifecycle_to_kodo_ui, mzd_stream_to_kodo,
    mzd_usb_bundle_to_kodo_ui, mzd_vol_to_kodo, mzd_volume_ui_to_kodo_input,
};

use crate::guest_storage::GuestStorage;
use mzd_protocol::{
    AckStatus, HAL_SOCK_FILE, HEALTHY_FILE, HalClient, HalCommand, HalFrame, HalHello,
    INPUT_SOCK_FILE, InputClient, MzdInputEvent, ProtocolError, STATE_SHM_FILE, StateShmReader,
    StateSnapshot,
};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const RECONNECT_INTERVAL: Duration = Duration::from_millis(150);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const HAL_ERR_LOG_INTERVAL: Duration = Duration::from_secs(5);
const MAX_CLAIM_READS_PER_TICK: usize = 64;
pub(crate) const MAX_BUFFERED_HAL_FRAMES: usize = 256;

/// Pure-binary `/run/mzd/*` Guest client with non-blocking auto-reconnect and atomic DRM claim.
pub struct MzdGuestClient {
    run_dir: PathBuf,
    shm: Option<StateShmReader>,
    input: Option<InputClient>,
    /// True once `/run/mzd/input.sock` ownership has been handed off to `RealtimeInputBridge`.
    input_delegated: bool,
    hal: Option<HalClient>,
    next_cmd_id: u32,
    last_reconnect: Option<Instant>,
    last_heartbeat: Option<Instant>,
    heartbeat_seq: u32,
    hello: Option<HalHello>,
    last_snapshot: StateSnapshot,
    buffered_frames: VecDeque<HalFrame>,
    guest_ready_sent: bool,
    seen_unknown_opcodes: [u16; 16],
    seen_unknown_opcode_len: usize,
    last_hal_err_log: Option<Instant>,
    suppressed_hal_errs: u32,
    last_input_err_log: Option<Instant>,
    suppressed_input_errs: u32,
}

impl MzdGuestClient {
    pub fn new(run_dir: impl Into<PathBuf>) -> Self {
        Self {
            run_dir: run_dir.into(),
            shm: None,
            input: None,
            input_delegated: false,
            hal: None,
            next_cmd_id: 1,
            last_reconnect: None,
            last_heartbeat: None,
            heartbeat_seq: 0,
            hello: None,
            // Sentinel invalid header (`magic = [0; 4]`) so `read_state().is_valid_header()`
            // stays strictly `false` until the first valid committed `state.shm` snapshot arrives.
            last_snapshot: StateSnapshot {
                magic: [0; 4],
                ..Default::default()
            },
            buffered_frames: VecDeque::new(),
            guest_ready_sent: false,
            seen_unknown_opcodes: [0; 16],
            seen_unknown_opcode_len: 0,
            last_hal_err_log: None,
            suppressed_hal_errs: 0,
            last_input_err_log: None,
            suppressed_input_errs: 0,
        }
    }

    /// Tear down the current `hal.sock` session and purge every session-scoped buffer/flag so
    /// frames or cached `HalHello` state from a dead connection can never leak across reconnects.
    fn drop_hal(&mut self) {
        self.hal = None;
        self.buffered_frames.clear();
        self.guest_ready_sent = false;
        self.hello = None;
    }

    /// Log each unknown additive Layer-1 opcode once (bounded 16-slot stack table) without
    /// tearing down the active `hal.sock` session.
    fn log_unknown_opcode_once(&mut self, op: u16) {
        let seen = &self.seen_unknown_opcodes[..self.seen_unknown_opcode_len];
        if seen.contains(&op) {
            return;
        }
        if self.seen_unknown_opcode_len < self.seen_unknown_opcodes.len() {
            self.seen_unknown_opcodes[self.seen_unknown_opcode_len] = op;
            self.seen_unknown_opcode_len += 1;
            gl_warn!("MZD_HAL_UNKNOWN_OPCODE: opcode=0x{op:04x} (skipping frame)");
        } else {
            self.log_hal_err_rate_limited(
                "MZD_HAL_UNKNOWN_OPCODE",
                &format!("opcode=0x{op:04x} (table_full)"),
            );
        }
    }

    fn log_hal_err_rate_limited(&mut self, tag: &str, detail: &str) {
        let now = Instant::now();
        if self
            .last_hal_err_log
            .is_none_or(|prev| now.saturating_duration_since(prev) >= HAL_ERR_LOG_INTERVAL)
        {
            let suppressed = std::mem::take(&mut self.suppressed_hal_errs);
            self.last_hal_err_log = Some(now);
            gl_warn!("{tag}: {detail} (suppressed={suppressed})");
        } else {
            self.suppressed_hal_errs = self.suppressed_hal_errs.saturating_add(1);
        }
    }

    fn log_input_err_rate_limited(&mut self, detail: &str) {
        let now = Instant::now();
        if self
            .last_input_err_log
            .is_none_or(|prev| now.saturating_duration_since(prev) >= HAL_ERR_LOG_INTERVAL)
        {
            let suppressed = std::mem::take(&mut self.suppressed_input_errs);
            self.last_input_err_log = Some(now);
            gl_warn!("MZD_INPUT_RECV_ERR: {detail} (suppressed={suppressed})");
        } else {
            self.suppressed_input_errs = self.suppressed_input_errs.saturating_add(1);
        }
    }

    pub fn new_default() -> Self {
        Self::new(mzd_protocol::runtime_dir())
    }

    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    pub fn hello(&self) -> Option<&HalHello> {
        self.hello.as_ref()
    }

    pub fn is_connected(&self) -> bool {
        self.shm.is_some() && self.hal.is_some()
    }

    pub fn hal_raw_fd(&self) -> Option<RawFd> {
        self.hal.as_ref().map(HalClient::raw_fd)
    }

    pub fn input_raw_fd(&self) -> Option<RawFd> {
        self.input.as_ref().map(InputClient::raw_fd)
    }

    /// Hand off `/run/mzd/input.sock` ownership to `RealtimeInputBridge` so `maybe_reconnect()`
    /// never opens a duplicate connection while `gl-input-rt` owns the stream.
    pub fn take_input_client(&mut self) -> Option<InputClient> {
        self.input_delegated = true;
        self.input.take()
    }

    /// Bounded startup connect wait (`mzdd` binds `/run/mzd/*` in `< 20 ms`).
    #[must_use]
    pub fn connect_with_wait(&mut self, max_wait: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        loop {
            self.try_connect_all();
            if self.shm.is_some()
                && (self.input_delegated || self.input.is_some())
                && self.hal.is_some()
            {
                return true;
            }
            if Instant::now() >= deadline {
                return self.shm.is_some() || self.hal.is_some();
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn try_connect_all(&mut self) {
        if self.shm.is_none()
            && let Ok(r) = StateShmReader::open(&self.run_dir.join(STATE_SHM_FILE))
        {
            if let Some(fresh) = r.try_read()
                && fresh.is_valid_header()
            {
                self.last_snapshot = fresh;
            }
            self.shm = Some(r);
        }
        if !self.input_delegated
            && self.input.is_none()
            && let Ok(c) = InputClient::connect(&self.run_dir.join(INPUT_SOCK_FILE))
        {
            self.input = Some(c);
        }
        if self.hal.is_none()
            && let Ok(c) = HalClient::connect(&self.run_dir.join(HAL_SOCK_FILE))
        {
            if let Err(e) = c.set_nonblocking(true) {
                gl_warn!("MZD_HAL_NONBLOCK_ERR: {e}");
            }
            self.buffered_frames.clear();
            self.hello = None;
            self.guest_ready_sent = false;
            self.hal = Some(c);
        }
    }

    /// Non-blocking 150 ms-paced reconnect if any Layer-1 endpoint dropped or restarted.
    pub fn maybe_reconnect(&mut self) {
        if self.shm.is_some()
            && (self.input_delegated || self.input.is_some())
            && self.hal.is_some()
        {
            return;
        }
        if self
            .last_reconnect
            .is_some_and(|t| t.elapsed() < RECONNECT_INTERVAL)
        {
            return;
        }
        self.last_reconnect = Some(Instant::now());
        self.try_connect_all();
    }

    /// Atomically claim DRM Master from `mzdd` (`CmdClaimDrmMaster`), waiting strictly until
    /// `Ack::Ok` so `mzdd` clears `guest_drm_yielded`, drops any active DRM failover, and arms
    /// the post-claim GC2000 EGL init grace BEFORE the Guest reopens KMS.
    pub fn claim_drm_master(&mut self, max_wait: Duration) -> bool {
        let Some(cmd_id) = self.send_cmd_ack(HalCommand::ClaimDrmMaster) else {
            return false;
        };
        let deadline = Instant::now() + max_wait;
        while Instant::now() < deadline {
            if self.hal.is_none() {
                return false;
            }
            for _ in 0..MAX_CLAIM_READS_PER_TICK {
                if Instant::now() >= deadline {
                    break;
                }
                let Some(hal) = self.hal.as_mut() else {
                    return false;
                };
                match hal.try_recv() {
                    Ok(Some(HalFrame::Ack { id, ack })) if id == cmd_id => {
                        return ack.status == AckStatus::Ok;
                    }
                    Ok(Some(frame)) => {
                        if let HalFrame::Hello(ref h) = frame {
                            self.hello = Some((**h).clone());
                        }
                        if self.buffered_frames.len() >= MAX_BUFFERED_HAL_FRAMES {
                            let _ = self.buffered_frames.pop_front();
                            self.log_hal_err_rate_limited(
                                "MZD_HAL_BUFFER_OVERFLOW",
                                &format!("cap={MAX_BUFFERED_HAL_FRAMES} dropping_oldest=true"),
                            );
                        }
                        self.buffered_frames.push_back(frame);
                    }
                    Ok(None) => break,
                    Err(ProtocolError::UnknownOpcode(op)) => {
                        self.log_unknown_opcode_once(op);
                    }
                    Err(e) => {
                        let detail = e.to_string();
                        self.drop_hal();
                        self.log_hal_err_rate_limited("MZD_HAL_CLAIM_RECV_ERR", &detail);
                        return false;
                    }
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        !self.read_state().is_drm_failover()
    }

    /// Atomically claim DRM Master if `mzdd` currently owns FMVSS 111 DRM Reverse Failover,
    /// waiting strictly until `Ack::Ok` before opening KMS.
    pub fn claim_drm_master_if_failover(&mut self, max_wait: Duration) -> bool {
        let snap = self.read_state();
        if !snap.is_drm_failover() {
            return false;
        }
        self.claim_drm_master(max_wait)
    }

    /// Zero-syscall `< 50 ns` seqlock read of live vehicle hardware state.
    /// Retains the last valid committed snapshot whenever the writer is mid-update
    /// (`try_read() == None`) or the header is uninitialized, preventing 1-frame zeroed-flag glitches.
    #[inline]
    pub fn read_state(&mut self) -> StateSnapshot {
        if let Some(ref shm) = self.shm
            && let Some(fresh) = shm.try_read()
            && fresh.is_valid_header()
        {
            self.last_snapshot = fresh;
        }
        self.last_snapshot
    }

    /// Drain up to 128 16-byte binary input events from `/run/mzd/input.sock` (zero JSON).
    pub fn drain_input(&mut self, out: &mut Vec<MzdInputEvent>) {
        out.clear();
        let Some(ref mut inp) = self.input else {
            return;
        };
        let mut recv_err: Option<String> = None;
        for _ in 0..128 {
            match inp.try_recv() {
                Ok(Some(ev)) => out.push(ev),
                Ok(None) => break,
                Err(e) => {
                    recv_err = Some(e.to_string());
                    self.input = None;
                    break;
                }
            }
        }
        if let Some(detail) = recv_err {
            self.log_input_err_rate_limited(&detail);
        }
    }

    /// Drain all buffered + newly received binary frames from `/run/mzd/hal.sock`.
    pub fn drain_hal(&mut self, out: &mut Vec<HalFrame>) {
        out.clear();
        while let Some(f) = self.buffered_frames.pop_front() {
            out.push(f);
        }
        if self.hal.is_none() {
            return;
        }
        for _ in 0..64 {
            let Some(hal) = self.hal.as_mut() else {
                break;
            };
            match hal.try_recv() {
                Ok(Some(frame)) => {
                    if let HalFrame::Hello(ref h) = frame {
                        self.hello = Some((**h).clone());
                    }
                    out.push(frame);
                }
                Ok(None) => break,
                Err(ProtocolError::UnknownOpcode(op)) => {
                    self.log_unknown_opcode_once(op);
                }
                Err(e) => {
                    let detail = e.to_string();
                    self.drop_hal();
                    self.log_hal_err_rate_limited("MZD_HAL_RECV_ERR", &detail);
                    break;
                }
            }
        }
    }

    #[must_use]
    pub fn send_cmd(&mut self, cmd: HalCommand) -> Option<u32> {
        self.send_cmd_inner(cmd, false)
    }

    #[must_use]
    pub fn send_cmd_ack(&mut self, cmd: HalCommand) -> Option<u32> {
        self.send_cmd_inner(cmd, true)
    }

    fn send_cmd_inner(&mut self, cmd: HalCommand, want_ack: bool) -> Option<u32> {
        let label = hal_command_label(&cmd);
        let id = self.next_cmd_id;
        let send_res = match self.hal.as_ref() {
            Some(hal) => {
                self.next_cmd_id = self.next_cmd_id.wrapping_add(1).max(1);
                hal.send_cmd(id, want_ack, cmd)
            }
            None => {
                self.log_hal_err_rate_limited(
                    "MZD_HAL_SEND_ERR",
                    &format!("cmd={label} reason=hal_disconnected"),
                );
                return None;
            }
        };
        match send_res {
            Ok(()) => Some(id),
            Err(ProtocolError::Io(ref io_err)) if io_err.kind() == ErrorKind::WouldBlock => {
                // Transient backpressure on non-blocking `hal.sock`: keep the session alive and
                // fail loudly without blocking the 60 Hz compositor loop.
                self.log_hal_err_rate_limited(
                    "MZD_HAL_SEND_WOULDBLOCK",
                    &format!("cmd={label} id={id} err={io_err}"),
                );
                None
            }
            Err(e) => {
                self.drop_hal();
                self.log_hal_err_rate_limited(
                    "MZD_HAL_SEND_ERR",
                    &format!("cmd={label} id={id} err={e}"),
                );
                None
            }
        }
    }

    /// Returns `true` iff `CmdGuestReady` has already been sent on the current `hal.sock`
    /// connection (reset to `false` on any fresh connect / reconnect).
    pub fn is_guest_ready_sent(&self) -> bool {
        self.guest_ready_sent
    }

    /// Notify `mzdd` that Frame 0 rendered (`CmdGuestReady { caps }`) and return the sent HAL
    /// command ID so callers can track its `HalAck`.
    ///
    /// Under Fork A, `mzdd` itself owns `/run/mzd/healthy` and sets `MzdFlags::GUEST_READY`
    /// upon receiving `CmdGuestReady`; Guests never write into `/run/mzd/`.
    #[must_use]
    pub fn signal_guest_ready_id(&mut self, caps: u32) -> Option<u32> {
        if self.guest_ready_sent {
            return None;
        }
        let id = self.send_cmd_ack(HalCommand::GuestReady { caps })?;
        self.guest_ready_sent = true;
        Some(id)
    }

    /// Notify `mzdd` that Frame 0 rendered (`CmdGuestReady { caps }`).
    #[must_use]
    pub fn signal_guest_ready(&mut self, caps: u32) -> bool {
        self.signal_guest_ready_id(caps).is_some()
    }

    /// Emit 1 Hz `CmdGuestHeartbeat` liveness pulse (zero `Instant - Duration`!).
    pub fn tick_heartbeat(&mut self) {
        if self.hal.is_none() {
            return;
        }
        let due = self
            .last_heartbeat
            .is_none_or(|t| t.elapsed() >= HEARTBEAT_INTERVAL);
        if due {
            self.last_heartbeat = Some(Instant::now());
            self.heartbeat_seq = self.heartbeat_seq.wrapping_add(1);
            if self
                .send_cmd(HalCommand::GuestHeartbeat {
                    seq: self.heartbeat_seq,
                })
                .is_none()
            {
                self.log_hal_err_rate_limited(
                    "MZD_HEARTBEAT_SEND_ERR",
                    &format!("seq={}", self.heartbeat_seq),
                );
            }
        }
    }

    /// Flush `$MZD_GUEST_DIR` atomically inside Mazda's 250 ms budget and send `CmdPowerdownReady`.
    pub fn handle_shutdown_quiesce(&mut self, storage: &mut GuestStorage) {
        if let Err(e) = storage.flush() {
            gl_warn!("MZD_GUEST_STORAGE_QUIESCE_ERR: {e}");
        }
        if self.send_cmd_ack(HalCommand::PowerdownReady).is_none() {
            gl_warn!("MZD_POWERDOWN_READY_SEND_ERR: failed to dispatch CmdPowerdownReady");
        }
    }

    /// Block briefly until `hal.sock` or `input.sock` becomes readable, or `timeout_ms` elapses.
    pub fn wait_readable(&self, timeout_ms: i32) {
        self.wait_readable_with_extra(timeout_ms, None);
    }

    /// Block briefly until `hal.sock`, `input.sock`, or an optional auxiliary wakeup FD (e.g.
    /// `RealtimeInputBridge::wake_raw_fd()`) becomes readable, or `timeout_ms` elapses.
    pub fn wait_readable_with_extra(&self, timeout_ms: i32, extra_fd: Option<RawFd>) {
        let mut pfds = [
            libc::pollfd {
                fd: self.hal_raw_fd().unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.input_raw_fd().unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: extra_fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        if pfds[0].fd < 0 && pfds[1].fd < 0 && pfds[2].fd < 0 {
            thread::sleep(Duration::from_millis(timeout_ms.max(1) as u64));
            return;
        }
        // SAFETY: `pfds` is a valid stack-allocated array of 3 `libc::pollfd` entries whose live
        // FDs (or `-1` sentinels) remain valid across the synchronous `poll()` call.
        unsafe {
            let _ = libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms);
        }
    }
}

/// Headless `/run/mzd/*` smoke check (exercises live `mzd-vm` or `mzdd` without opening DRM).
///
/// Sends `caps = 0` (safe-by-default cooperative Reverse failover) so running a headless smoke
/// probe on live hardware never leaves `CAP_REVERSE_RENDER` opt-out latched after exit.
pub fn run_mzd_smoke(run_dir: &Path) -> Result<(), String> {
    let mut client = MzdGuestClient::new(run_dir);
    if !client.connect_with_wait(Duration::from_secs(3)) {
        return Err(format!(
            "failed to connect to /run/mzd/* under {}",
            run_dir.display()
        ));
    }
    if !client.signal_guest_ready(0) {
        return Err("failed to send CmdGuestReady(0)".into());
    }

    let mut frames = Vec::new();
    let mut inputs = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut got_hello = false;
    while Instant::now() < deadline {
        client.drain_hal(&mut frames);
        for f in &frames {
            if matches!(f, HalFrame::Hello(_)) {
                got_hello = true;
            }
        }
        client.drain_input(&mut inputs);
        let snap = client.read_state();
        if got_hello && snap.is_guest_ready() && run_dir.join(HEALTHY_FILE).is_file() {
            break;
        }
        client.wait_readable(20);
    }
    if !got_hello {
        return Err("did not receive EvtHello from mzdd".into());
    }
    let snap = client.read_state();
    if !snap.is_valid_header() {
        return Err("invalid MZDS header in state.shm".into());
    }
    if !snap.is_guest_ready() && !run_dir.join(HEALTHY_FILE).is_file() {
        return Err(
            "mzdd did not publish healthy sentinel / GUEST_READY after CmdGuestReady".into(),
        );
    }
    println!(
        "GREENLIGHT_MZD_SMOKE_OK: run_dir={} board={} reverse={} guest_ready={} vol={}/{} bl={}%",
        run_dir.display(),
        client
            .hello()
            .map(|h| h.board_id.as_str())
            .unwrap_or("unknown"),
        snap.is_reverse(),
        snap.is_guest_ready(),
        snap.volume,
        snap.max_volume,
        snap.backlight_pct
    );
    Ok(())
}
