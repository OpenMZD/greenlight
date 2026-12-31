// SPDX-License-Identifier: GPL-3.0-or-later
//! Cancel-aware RFC 4330 / RFC 5905 UDP SNTPv4 clock fallback (backed by `sntpc`) for cold-boot
//! `1970-01-01` RTC recovery prior to HTTPS telemetry uploads and SSH certificate validation.
//!
//! When a 12 V battery disconnect leaves `CLOCK_REALTIME` before `2025-01-01` and neither GPS
//! nor CarPlay has set wall time yet, `rustls` rejects valid HTTPS certificates with
//! `NotValidYet` and OpenSSH rejects time-bounded user certificates. This helper queries public
//! SNTP servers over UDP 123 (bounded `<= 2 s` total), validates stratum `1..=15`, `LI != 3`,
//! server mode `4`, exact 8-byte originate timestamp nonce, root distance, and UTC bounds
//! `2025..=2100`, and steps `CLOCK_REALTIME` on Linux strictly when unsynced.

use crate::crypto::fill_os_random;
use sntpc::{
    Error as SntpcError, NtpContext, NtpTimestampGenerator, NtpUdpSocket, SendRequestResult,
    fraction_to_nanoseconds, sntp_process_response, sntp_send_request,
};
use std::cell::Cell;
use std::future::{Future, ready};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::task::{Context, Poll, Waker};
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

/// Midpoint of `MIN_VALID_UTC_SECS..=MAX_VALID_UTC_SECS` (~2063), within 38 years of both ends
/// (< 68-year half-era) so `sntpc` reconstructs Era-0 and Era-1 timestamps accurately even when
/// local `CLOCK_REALTIME` cold-boots at `1970-01-01`.
const SNTP_ERA_PIVOT_UTC_SECS: u64 =
    MIN_VALID_UTC_SECS + (MAX_VALID_UTC_SECS - MIN_VALID_UTC_SECS) / 2;

/// Default bounded total SNTP fallback budget across all servers (`2 s`).
pub const DEFAULT_SNTP_TOTAL_TIMEOUT: Duration = Duration::from_secs(2);

/// Default RFC 4330 SNTP fallback servers (Cloudflare primary, NTP Pool fallback).
pub const DEFAULT_SNTP_SERVERS: &[&str] = &["time.cloudflare.com:123", "pool.ntp.org:123"];

const POLL_SLICE: Duration = Duration::from_millis(25);
const PER_SERVER_MAX_WAIT: Duration = Duration::from_millis(850);
const MAX_ADDRS_PER_HOST: usize = 2;
const DUMMY_PEER_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 123);

/// Validated UTC timestamp parsed from an RFC 4330 / RFC 5905 SNTPv4 server reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SntpTime {
    pub unix_secs: u64,
    pub nanos: u32,
    pub stratum: u8,
}

/// Opaque originate-nonce token produced by [`build_sntp_request`] and checked by
/// [`parse_sntp_response`].
#[derive(Debug, Clone, Copy)]
pub struct SntpRequestToken(SendRequestResult);

/// Outcome of [`sync_clock_if_unsynced`] / [`sync_clock_if_unsynced_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SntpSyncOutcome {
    /// Local wall clock was already `>= 2025-01-01`; zero SNTP traffic sent.
    AlreadyValid,
    /// Wall clock was `< 2025-01-01`, SNTP succeeded, and the clock setter stepped time.
    Stepped(SntpTime),
}

/// Errors produced during RFC 4330 / RFC 5905 SNTP exchange or validation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SntpError {
    #[error("SNTP sync cancelled")]
    Cancelled,
    #[error("SNTP nonce RNG failed: {0}")]
    RngFailed(String),
    #[error("SNTP UDP I/O error: {0}")]
    Io(String),
    #[error("no reachable IPv4 SNTP servers")]
    NoReachableServers,
    #[error("SNTP query timed out")]
    Timeout,
    #[error("SNTP reply too short ({0} < {SNTP_PACKET_LEN})")]
    PacketTooShort(usize),
    #[error("SNTP server LI=3 (unsynchronized)")]
    UnsynchronizedLeapIndicator,
    #[error("SNTP invalid version or mode: {0}")]
    InvalidVersionOrMode(&'static str),
    #[error("SNTP server returned Kiss-o'-Death (stratum 0)")]
    KissOfDeath,
    #[error("SNTP invalid stratum (expected 1..=15)")]
    InvalidStratum,
    #[error("SNTP server response rejected: {0}")]
    InvalidServerResponse(&'static str),
    #[error("SNTP originate timestamp nonce mismatch")]
    NonceMismatch,
    #[error("SNTP UTC timestamp {0} outside 2025..=2100")]
    TimestampOutOfRange(u64),
    #[error("failed stepping CLOCK_REALTIME: {0}")]
    ClockSetFailed(String),
}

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

/// Convert a Unix UTC timestamp (`2025..=2100`) to its 32-bit NTP seconds value (Era 0 or Era 1).
#[inline]
pub fn unix_secs_to_ntp_u32(unix_secs: u64) -> u32 {
    unix_secs.wrapping_add(NTP_TO_UNIX_EPOCH_SECS) as u32
}

#[derive(Clone, Copy)]
struct FixedTimestampGen(u64, u32);

impl FixedTimestampGen {
    fn from_seed(seed: &[u8; 8]) -> Self {
        let unix_secs = u64::from(u32::from_be_bytes([seed[0], seed[1], seed[2], seed[3]]));
        let mut subsec_micros =
            u32::from_be_bytes([seed[4], seed[5], seed[6], seed[7]]) % 1_000_000;
        // Guarantee a non-zero wire transmit/originate timestamp even for the 1-in-2^52 wrap seed.
        if unix_secs_to_ntp_u32(unix_secs) == 0 && subsec_micros == 0 {
            subsec_micros = 1;
        }
        Self(unix_secs, subsec_micros)
    }
}

impl NtpTimestampGenerator for FixedTimestampGen {
    fn init(&mut self) {}
    fn timestamp_sec(&self) -> u64 {
        self.0
    }
    fn timestamp_subsec_micros(&self) -> u32 {
        self.1
    }
}

enum InMemorySntpSocket<'a> {
    Capture(&'a Cell<[u8; SNTP_PACKET_LEN]>),
    Reply(&'a [u8]),
}

impl NtpUdpSocket for InMemorySntpSocket<'_> {
    fn send_to(&self, buf: &[u8], _addr: SocketAddr) -> impl Future<Output = sntpc::Result<usize>> {
        let Self::Capture(slot) = self else {
            return ready(Err(SntpcError::Network));
        };
        let Ok(pkt): Result<[u8; SNTP_PACKET_LEN], _> = buf.try_into() else {
            return ready(Err(SntpcError::Network));
        };
        slot.set(pkt);
        ready(Ok(SNTP_PACKET_LEN))
    }

    fn recv_from(
        &self,
        buf: &mut [u8],
    ) -> impl Future<Output = sntpc::Result<(usize, SocketAddr)>> {
        let Self::Reply(pkt) = self else {
            return ready(Err(SntpcError::Network));
        };
        let n = pkt.len().min(buf.len());
        buf[..n].copy_from_slice(&pkt[..n]);
        ready(Ok((n, DUMMY_PEER_ADDR)))
    }
}

fn poll_ready<F: Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => unreachable!("in-memory sntpc socket futures always resolve immediately"),
    }
}

/// Build a 48-byte RFC 4330 SNTPv4 client request (`LI=0, VN=4, Mode=3`) via `sntpc`, embedding
/// a CSPRNG-derived anti-spoofing originate timestamp nonce and returning its verification token.
pub fn build_sntp_request(seed: &[u8; 8]) -> ([u8; SNTP_PACKET_LEN], SntpRequestToken) {
    let slot = Cell::new([0u8; SNTP_PACKET_LEN]);
    let send_res = poll_ready(sntp_send_request(
        DUMMY_PEER_ADDR,
        &InMemorySntpSocket::Capture(&slot),
        NtpContext::new(FixedTimestampGen::from_seed(seed)),
    ))
    .expect("in-memory SNTP request encoding is infallible");
    (slot.get(), SntpRequestToken(send_res))
}

/// Strictly validate an RFC 4330 / RFC 5905 SNTPv4 server reply via `sntpc`, checking packet
/// length, exact originate timestamp echo, mode (`4`), stratum (`1..=15` and KoD rejection),
/// leap indicator (`LI != 3`), version, root distance, reference timestamp ordering, Era-0/Era-1
/// rollover reconstruction, and UTC year bounds (`2025..=2100`).
pub fn parse_sntp_response(pkt: &[u8], token: SntpRequestToken) -> Result<SntpTime, SntpError> {
    let res = poll_ready(sntp_process_response(
        DUMMY_PEER_ADDR,
        &InMemorySntpSocket::Reply(pkt),
        NtpContext::new(FixedTimestampGen(SNTP_ERA_PIVOT_UTC_SECS, 0)),
        token.0,
    ))
    .map_err(|err| map_sntpc_error(err, pkt.len()))?;

    let unix_secs = res.sec();
    if !(MIN_VALID_UTC_SECS..=MAX_VALID_UTC_SECS).contains(&unix_secs) {
        return Err(SntpError::TimestampOutOfRange(unix_secs));
    }
    Ok(SntpTime {
        unix_secs,
        nanos: fraction_to_nanoseconds(res.sec_fraction()),
        stratum: res.stratum(),
    })
}

fn map_sntpc_error(err: SntpcError, pkt_len: usize) -> SntpError {
    match err {
        SntpcError::IncorrectPayload => SntpError::PacketTooShort(pkt_len),
        SntpcError::IncorrectOriginTimestamp => SntpError::NonceMismatch,
        SntpcError::UnsynchronizedClock => SntpError::UnsynchronizedLeapIndicator,
        SntpcError::IncorrectMode => SntpError::InvalidVersionOrMode("unexpected mode"),
        SntpcError::IncorrectResponseVersion => {
            SntpError::InvalidVersionOrMode("unsupported version")
        }
        SntpcError::KissOfDeath(_) => SntpError::KissOfDeath,
        SntpcError::IncorrectStratumHeaders => SntpError::InvalidStratum,
        SntpcError::InvalidTimestamp => SntpError::TimestampOutOfRange(0),
        SntpcError::ExcessiveRootDistance => {
            SntpError::InvalidServerResponse("excessive root distance")
        }
        SntpcError::BackwardReferenceTimestamp => {
            SntpError::InvalidServerResponse("backward reference timestamp")
        }
        SntpcError::ResponseAddressMismatch | SntpcError::Network | SntpcError::AddressResolve => {
            SntpError::Io("SNTP datagram validation error".to_string())
        }
        _ => SntpError::InvalidServerResponse("unrecognized SNTP error"),
    }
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
    let mut seed = [0u8; 8];
    fill_os_random(&mut seed).map_err(|e| SntpError::RngFailed(e.to_string()))?;
    let (req, token) = build_sntp_request(&seed);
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
                match parse_sntp_response(&buf[..n], token) {
                    Ok(t) => return Ok(t),
                    Err(e) => {
                        // Fail fast on explicit server rejection (KoD/LI=3/bad stratum/clock)
                        // rather than idling until the server timeout slice expires.
                        if matches!(
                            e,
                            SntpError::UnsynchronizedLeapIndicator
                                | SntpError::KissOfDeath
                                | SntpError::InvalidStratum
                                | SntpError::TimestampOutOfRange(_)
                                | SntpError::InvalidServerResponse(_)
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
