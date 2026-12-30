// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-dependency, cancel-aware RFC 4330 UDP SNTPv4 clock fallback for cold-boot `1970-01-01`
//! RTC recovery prior to HTTPS telemetry uploads.
//!
//! When a 12 V battery disconnect leaves `CLOCK_REALTIME` before `2025-01-01` and neither GPS
//! nor CarPlay has set wall time yet, `rustls` rejects valid HTTPS certificates with
//! `NotValidYet`. This helper queries public SNTP servers over UDP 123 (bounded `<= 2 s` total),
//! validates stratum `1..=15`, `LI != 3`, server mode `4`, exact 8-byte originate timestamp nonce,
//! and UTC bounds `2025..=2100`, and steps `CLOCK_REALTIME` on Linux strictly when unsynced.

use crate::crypto::fill_os_random;
use std::fmt;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Standard RFC 4330 SNTPv4 packet size (48 bytes).
pub const SNTP_PACKET_LEN: usize = 48;

/// Seconds between the NTP epoch (`1900-01-01T00:00:00Z`) and Unix epoch (`1970-01-01T00:00:00Z`).
pub const NTP_TO_UNIX_EPOCH_SECS: u64 = 2_208_988_800;

/// Minimum accepted UTC timestamp (`2025-01-01T00:00:00Z`). Also the wall-clock threshold below
/// which [`sync_clock_if_unsynced`] triggers an SNTP query.
pub const MIN_VALID_UTC_SECS: u64 = 1_735_689_600;

/// Maximum accepted UTC timestamp (`2100-12-31T23:59:59Z`, inclusive `2025..=2100`).
pub const MAX_VALID_UTC_SECS: u64 = 4_133_980_799;

/// Default bounded total SNTP fallback budget across all servers (`2 s`).
pub const DEFAULT_SNTP_TOTAL_TIMEOUT: Duration = Duration::from_secs(2);

/// Default RFC 4330 SNTP fallback servers (Cloudflare primary, NTP Pool fallback).
pub const DEFAULT_SNTP_SERVERS: &[&str] = &["time.cloudflare.com:123", "pool.ntp.org:123"];

const POLL_SLICE: Duration = Duration::from_millis(25);
const PER_SERVER_MAX_WAIT: Duration = Duration::from_millis(850);
const MAX_ADDRS_PER_HOST: usize = 2;

/// Validated UTC timestamp parsed from an RFC 4330 SNTPv4 server reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SntpTime {
    pub unix_secs: u64,
    pub nanos: u32,
    pub stratum: u8,
}

/// Outcome of [`sync_clock_if_unsynced`] / [`sync_clock_if_unsynced_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SntpSyncOutcome {
    /// Local wall clock was already `>= 2025-01-01`; zero SNTP traffic sent.
    AlreadyValid,
    /// Wall clock was `< 2025-01-01`, SNTP succeeded, and the clock setter stepped time.
    Stepped(SntpTime),
}

/// Errors produced during RFC 4330 SNTP exchange or validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SntpError {
    Cancelled,
    RngFailed(String),
    Io(String),
    NoReachableServers,
    Timeout,
    PacketTooShort(usize),
    UnsynchronizedLeapIndicator,
    InvalidVersionOrMode { version: u8, mode: u8 },
    InvalidStratum(u8),
    NonceMismatch,
    TimestampOutOfRange(u64),
    ClockSetFailed(String),
}

impl fmt::Display for SntpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "SNTP sync cancelled"),
            Self::RngFailed(s) => write!(f, "SNTP nonce RNG failed: {s}"),
            Self::Io(s) => write!(f, "SNTP UDP I/O error: {s}"),
            Self::NoReachableServers => write!(f, "no reachable IPv4 SNTP servers"),
            Self::Timeout => write!(f, "SNTP query timed out"),
            Self::PacketTooShort(n) => write!(f, "SNTP reply too short ({n} < {SNTP_PACKET_LEN})"),
            Self::UnsynchronizedLeapIndicator => write!(f, "SNTP server LI=3 (unsynchronized)"),
            Self::InvalidVersionOrMode { version, mode } => {
                write!(f, "SNTP invalid version={version} mode={mode}")
            }
            Self::InvalidStratum(s) => write!(f, "SNTP invalid stratum={s} (expected 1..=15)"),
            Self::NonceMismatch => write!(f, "SNTP originate timestamp nonce mismatch"),
            Self::TimestampOutOfRange(s) => {
                write!(f, "SNTP UTC timestamp {s} outside 2025..=2100")
            }
            Self::ClockSetFailed(s) => write!(f, "failed stepping CLOCK_REALTIME: {s}"),
        }
    }
}

impl std::error::Error for SntpError {}

/// Return current wall-clock seconds since `UNIX_EPOCH` (0 if before 1970).
pub fn current_wall_clock_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// True when `unix_secs` is strictly below `2025-01-01T00:00:00Z` (cold-boot unsynced RTC).
#[inline]
pub const fn is_clock_unsynced(unix_secs: u64) -> bool {
    unix_secs < MIN_VALID_UTC_SECS
}

/// Build a 48-byte RFC 4330 SNTPv4 client request (`LI=0, VN=4, Mode=3`) embedding an 8-byte
/// anti-spoofing nonce in the Transmit Timestamp field (bytes `40..48`).
pub fn build_sntp_request(nonce: &[u8; 8]) -> [u8; SNTP_PACKET_LEN] {
    let mut pkt = [0u8; SNTP_PACKET_LEN];
    pkt[0] = 0x23; // LI=0 (0b00), VN=4 (0b100), Mode=3 client (0b011)
    pkt[40..48].copy_from_slice(nonce);
    pkt
}

/// Strictly validate an RFC 4330 SNTPv4 server reply against `expected_nonce`, checking packet
/// length, leap indicator (`LI != 3`), version (`3..=4`), server mode (`4`), stratum (`1..=15`),
/// exact originate timestamp echo (`bytes[24..32]`), and UTC year bounds (`2025..=2100`).
pub fn parse_sntp_response(pkt: &[u8], expected_nonce: &[u8; 8]) -> Result<SntpTime, SntpError> {
    if pkt.len() < SNTP_PACKET_LEN {
        return Err(SntpError::PacketTooShort(pkt.len()));
    }
    // Verify the echoed originate timestamp nonce first so delayed/spoofed wrong-nonce datagrams
    // with LI=3 or stratum=0 return NonceMismatch instead of aborting an active query.
    if &pkt[24..32] != expected_nonce {
        return Err(SntpError::NonceMismatch);
    }
    let li = (pkt[0] >> 6) & 0x03;
    let version = (pkt[0] >> 3) & 0x07;
    let mode = pkt[0] & 0x07;
    if li == 3 {
        return Err(SntpError::UnsynchronizedLeapIndicator);
    }
    if !(3..=4).contains(&version) || mode != 4 {
        return Err(SntpError::InvalidVersionOrMode { version, mode });
    }
    let stratum = pkt[1];
    if !(1..=15).contains(&stratum) {
        return Err(SntpError::InvalidStratum(stratum));
    }

    let ntp_secs = u32::from_be_bytes([pkt[40], pkt[41], pkt[42], pkt[43]]);
    let ntp_frac = u32::from_be_bytes([pkt[44], pkt[45], pkt[46], pkt[47]]);
    if ntp_secs == 0 && ntp_frac == 0 {
        return Err(SntpError::TimestampOutOfRange(0));
    }

    // RFC 4330 Section 3 era disambiguation: MSB=1 maps to Era 0 (1968..2036), MSB=0 maps to
    // Era 1 (2036..2104), covering the entire 2025..=2100 validity range seamlessly.
    let unix_secs = if (ntp_secs & 0x8000_0000) != 0 {
        u64::from(ntp_secs)
            .checked_sub(NTP_TO_UNIX_EPOCH_SECS)
            .ok_or(SntpError::TimestampOutOfRange(0))?
    } else {
        (u64::from(ntp_secs) + (1u64 << 32)) - NTP_TO_UNIX_EPOCH_SECS
    };
    if !(MIN_VALID_UTC_SECS..=MAX_VALID_UTC_SECS).contains(&unix_secs) {
        return Err(SntpError::TimestampOutOfRange(unix_secs));
    }

    let nanos = ((u64::from(ntp_frac) * 1_000_000_000) >> 32) as u32;
    Ok(SntpTime {
        unix_secs,
        nanos,
        stratum,
    })
}

/// Convert a Unix UTC timestamp (`2025..=2100`) to its 32-bit NTP seconds value (Era 0 or Era 1).
#[inline]
pub fn unix_secs_to_ntp_u32(unix_secs: u64) -> u32 {
    unix_secs.wrapping_add(NTP_TO_UNIX_EPOCH_SECS) as u32
}

/// Query explicit IPv4 SNTP socket addresses sequentially within `total_budget`, honoring `cancel`
/// within `<= 25 ms`. Returns the first strictly validated [`SntpTime`].
pub fn query_sntp_addrs(
    addrs: &[SocketAddr],
    total_budget: Duration,
    cancel: &AtomicBool,
) -> Result<SntpTime, SntpError> {
    if cancel.load(Ordering::Acquire) {
        return Err(SntpError::Cancelled);
    }
    let ipv4_addrs: Vec<SocketAddr> = addrs.iter().copied().filter(SocketAddr::is_ipv4).collect();
    if ipv4_addrs.is_empty() {
        return Err(SntpError::NoReachableServers);
    }

    let sock =
        UdpSocket::bind("0.0.0.0:0").map_err(|e| SntpError::Io(format!("UDP bind failed: {e}")))?;
    sock.set_read_timeout(Some(POLL_SLICE))
        .map_err(|e| SntpError::Io(format!("set_read_timeout failed: {e}")))?;

    let deadline = Instant::now() + total_budget;
    let mut last_err = SntpError::Timeout;
    let remaining_servers = ipv4_addrs.len();

    for (idx, &addr) in ipv4_addrs.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err(SntpError::Cancelled);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let left = (remaining_servers - idx) as u32;
        let per_addr_wait = (rem / left).max(Duration::from_millis(250)).min(rem);
        let addr_deadline = Instant::now() + per_addr_wait.min(PER_SERVER_MAX_WAIT);

        match query_single_addr(&sock, addr, addr_deadline, cancel) {
            Ok(t) => return Ok(t),
            Err(SntpError::Cancelled) => return Err(SntpError::Cancelled),
            Err(e) => last_err = e,
        }
    }

    Err(last_err)
}

fn query_single_addr(
    sock: &UdpSocket,
    addr: SocketAddr,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<SntpTime, SntpError> {
    let mut nonce = [0u8; 8];
    fill_os_random(&mut nonce).map_err(|e| SntpError::RngFailed(e.to_string()))?;
    if nonce == [0u8; 8] {
        nonce[7] = 1;
    }
    let req = build_sntp_request(&nonce);
    sock.send_to(&req, addr)
        .map_err(|e| SntpError::Io(format!("send_to {addr}: {e}")))?;

    let mut buf = [0u8; 64];
    let mut last_parse_err: Option<SntpError> = None;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SntpError::Cancelled);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(last_parse_err.unwrap_or(SntpError::Timeout));
        }
        let _ = sock.set_read_timeout(Some(POLL_SLICE.min(rem)));
        match sock.recv_from(&mut buf) {
            Ok((n, peer)) => {
                if peer != addr {
                    continue;
                }
                match parse_sntp_response(&buf[..n], &nonce) {
                    Ok(t) => return Ok(t),
                    Err(e) => {
                        // Fail fast on explicit server rejection (KoD/LI=3/bad stratum) rather
                        // than idling until the server timeout slice expires.
                        if matches!(
                            e,
                            SntpError::UnsynchronizedLeapIndicator
                                | SntpError::InvalidStratum(_)
                                | SntpError::TimestampOutOfRange(_)
                        ) {
                            return Err(e);
                        }
                        last_parse_err = Some(e);
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(SntpError::Io(format!("recv_from {addr}: {e}"))),
        }
    }
}

/// Resolve hostnames lazily (IPv4 only, matching STA `disable_ipv6=1`) and query SNTP servers
/// sequentially within `total_budget`, respecting `cancel` during both DNS resolution and UDP I/O.
pub fn query_sntp_hosts(
    hosts: &[&str],
    total_budget: Duration,
    cancel: &AtomicBool,
) -> Result<SntpTime, SntpError> {
    if hosts.is_empty() {
        return Err(SntpError::NoReachableServers);
    }
    let deadline = Instant::now() + total_budget;
    let mut last_err = SntpError::NoReachableServers;

    for (idx, &host) in hosts.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err(SntpError::Cancelled);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(SntpError::Timeout);
        }
        let left = (hosts.len() - idx) as u32;
        let host_budget = (rem / left).max(Duration::from_millis(500)).min(rem);
        let host_deadline = Instant::now() + host_budget;
        let addrs = match resolve_host_ipv4_cancelable(host, host_deadline, cancel) {
            Ok(a) if !a.is_empty() => a,
            Ok(_) => continue,
            Err(SntpError::Cancelled) => return Err(SntpError::Cancelled),
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        let udp_rem = host_deadline.saturating_duration_since(Instant::now());
        if udp_rem.is_zero() {
            last_err = SntpError::Timeout;
            continue;
        }
        match query_sntp_addrs(&addrs, udp_rem, cancel) {
            Ok(t) => return Ok(t),
            Err(SntpError::Cancelled) => return Err(SntpError::Cancelled),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn resolve_host_ipv4_cancelable(
    host: &str,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<Vec<SocketAddr>, SntpError> {
    if cancel.load(Ordering::Acquire) {
        return Err(SntpError::Cancelled);
    }
    if let Ok(addr) = host.parse::<SocketAddr>() {
        return Ok(if addr.is_ipv4() {
            vec![addr]
        } else {
            Vec::new()
        });
    }
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err(SntpError::Timeout);
    }
    let (tx, rx) = mpsc::sync_channel::<Vec<SocketAddr>>(1);
    let host_owned = host.to_string();
    if thread::Builder::new()
        .name("gl-sntp-dns".to_string())
        .spawn(move || {
            let addrs = host_owned
                .to_socket_addrs()
                .map(|iter| {
                    iter.filter(SocketAddr::is_ipv4)
                        .take(MAX_ADDRS_PER_HOST)
                        .collect()
                })
                .unwrap_or_default();
            let _ = tx.send(addrs);
        })
        .is_err()
    {
        return Err(SntpError::Io("spawn SNTP DNS thread failed".to_string()));
    }
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SntpError::Cancelled);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(SntpError::Timeout);
        }
        match rx.recv_timeout(POLL_SLICE.min(rem)) {
            Ok(addrs) => return Ok(addrs),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(Vec::new()),
        }
    }
}

/// Testable core for cold-boot SNTP fallback: skips all network I/O when `now_unix_secs()` is
/// already `>= 2025-01-01`; otherwise queries `addrs` and invokes `set_clock` with the validated
/// UTC timestamp.
pub fn sync_clock_if_unsynced_with<FNow, FSet>(
    addrs: &[SocketAddr],
    total_budget: Duration,
    cancel: &AtomicBool,
    now_unix_secs: FNow,
    mut set_clock: FSet,
) -> Result<SntpSyncOutcome, SntpError>
where
    FNow: FnOnce() -> u64,
    FSet: FnMut(SntpTime) -> Result<(), String>,
{
    if !is_clock_unsynced(now_unix_secs()) {
        return Ok(SntpSyncOutcome::AlreadyValid);
    }
    let synced = query_sntp_addrs(addrs, total_budget, cancel)?;
    set_clock(synced).map_err(SntpError::ClockSetFailed)?;
    Ok(SntpSyncOutcome::Stepped(synced))
}

/// Production cold-boot SNTP fallback: strictly no-op when `SystemTime::now() >= 2025-01-01`;
/// otherwise queries [`DEFAULT_SNTP_SERVERS`] within `total_budget` (`<= 2 s`) and steps Linux
/// `CLOCK_REALTIME` (only as root outside tests/simulators).
pub fn sync_clock_if_unsynced(
    total_budget: Duration,
    cancel: &AtomicBool,
) -> Result<SntpSyncOutcome, SntpError> {
    if !is_clock_unsynced(current_wall_clock_unix_secs()) {
        return Ok(SntpSyncOutcome::AlreadyValid);
    }
    let budget = total_budget.min(DEFAULT_SNTP_TOTAL_TIMEOUT);
    let synced = query_sntp_hosts(DEFAULT_SNTP_SERVERS, budget, cancel)?;
    step_linux_realtime_clock(synced)?;
    Ok(SntpSyncOutcome::Stepped(synced))
}

#[cfg(all(target_os = "linux", not(test)))]
fn step_linux_realtime_clock(t: SntpTime) -> Result<(), SntpError> {
    // Never mutate host/simulator CLOCK_REALTIME unless running as root outside mzd-vm.
    if std::env::var_os("MZD_SIM_DISPLAY_SHM").is_some_and(|v| !v.is_empty()) {
        return Err(SntpError::ClockSetFailed(
            "refusing clock_settime inside simulator".to_string(),
        ));
    }
    // SAFETY: `geteuid()` takes no pointers and has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err(SntpError::ClockSetFailed(
            "clock_settime requires root".to_string(),
        ));
    }
    let tv_sec = libc::time_t::try_from(t.unix_secs).map_err(|_| {
        SntpError::ClockSetFailed(format!("unix_secs {} overflows libc::time_t", t.unix_secs))
    })?;
    let nanos_i32 = i32::try_from(t.nanos)
        .ok()
        .filter(|&n| (0..1_000_000_000).contains(&n))
        .ok_or_else(|| SntpError::ClockSetFailed(format!("nanos {} out of range", t.nanos)))?;
    let ts = libc::timespec {
        tv_sec,
        tv_nsec: libc::c_long::from(nanos_i32),
    };
    // SAFETY: `ts` is a valid initialized `libc::timespec` for `CLOCK_REALTIME`.
    let rc = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) };
    if rc == 0 {
        Ok(())
    } else {
        Err(SntpError::ClockSetFailed(
            io::Error::last_os_error().to_string(),
        ))
    }
}

#[cfg(not(all(target_os = "linux", not(test))))]
fn step_linux_realtime_clock(_t: SntpTime) -> Result<(), SntpError> {
    Err(SntpError::ClockSetFailed(
        "CLOCK_REALTIME stepping requires Linux runtime".to_string(),
    ))
}
