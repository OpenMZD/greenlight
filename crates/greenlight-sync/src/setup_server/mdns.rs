// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust RFC 6762 `greenlight.local` mDNS A-record responder for the parked Kodo Companion.
//!
//! Answers IPv4 multicast (`224.0.0.251:5353`) and unicast DNS queries (`QR=0`, `QTYPE=A` or
//! `ANY`) for `greenlight.local` (case-insensitive) with a 44-byte RFC 6762 A record pointing at
//! the bound CarPlay SoftAP IPv4 address (`192.168.100.1`, TTL 120 s, cache-flush bit set).
//!
//! Binds `0.0.0.0:5353` with `SO_REUSEADDR` + `SO_REUSEPORT` and joins `224.0.0.251` strictly on
//! the bound AP IPv4 (`IP_ADD_MEMBERSHIP` + `IP_MULTICAST_IF`) so it coexists cleanly with
//! `cprxd`'s UDP 5353 AirPlay responder on `wlan0`. Startup bind failures are strictly fail-open.

use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Local mDNS hostname answered for the parked Kodo Companion HTTP server.
pub const COMPANION_MDNS_HOSTNAME: &str = "greenlight.local";

/// Uppercase ISO/IEC 18004 Alphanumeric QR URL (`23` chars -> compact Version 2-Q `25x25` QR).
pub const COMPANION_MDNS_URL: &str = "HTTP://GREENLIGHT.LOCAL";

/// Standard RFC 6762 IPv4 mDNS multicast group (`224.0.0.251`).
pub const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);

/// Standard RFC 6762 mDNS UDP port (`5353`).
pub const MDNS_PORT: u16 = 5353;

/// RFC 6762 host address record TTL (`120` seconds).
pub const MDNS_RECORD_TTL_SECS: u32 = 120;

/// RFC 6762 §6.7 legacy unicast response TTL cap (`10` seconds, cache-flush bit cleared).
pub const MDNS_LEGACY_UNICAST_TTL_SECS: u32 = 10;

/// Number of unsolicited startup announcements sent when the Companion server starts.
pub const MDNS_STARTUP_ANNOUNCE_COUNT: usize = 2;

/// Delay between unsolicited startup announcements (`250 ms`, interruptible on cancel).
pub const MDNS_STARTUP_ANNOUNCE_INTERVAL: Duration = Duration::from_millis(250);

/// Exact wire byte length of the standard port-5353 `greenlight.local` RFC 6762 A-record response.
pub const MDNS_A_RESPONSE_LEN: usize = 44;

/// Exact wire byte length of the RFC 6762 §6.7 legacy unicast response (`QDCOUNT=1`, `ANCOUNT=1`).
pub const MDNS_LEGACY_UNICAST_RESPONSE_LEN: usize = 66;

const DNS_HEADER_LEN: usize = 12;
const DNS_FLAG_RD: u16 = 0x0100;
const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_ANY: u16 = 255;
const DNS_CLASS_IN: u16 = 1;
const DNS_CLASS_ANY: u16 = 255;
const DNS_CLASS_QU_BIT: u16 = 0x8000;
const DNS_CLASS_CACHE_FLUSH_IN: u16 = 0x8001;
const DNS_MAX_QUESTIONS: u16 = 32;
const DNS_MAX_NAME_JUMPS: usize = 16;
const MDNS_MAX_PACKET_BYTES: usize = 1500;
const MDNS_POLL_SLICE: Duration = Duration::from_millis(25);

/// Parsed match from an inbound mDNS query targeting `greenlight.local`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MdnsQueryMatch {
    /// Original DNS transaction ID (echoed for RFC 6762 §6.7 legacy unicast queries).
    pub tx_id: u16,
    /// True when the matching question requested a unicast response (`QU` bit set, RFC 6762 §5.4).
    pub unicast_response: bool,
    /// Matched question QTYPE (`A = 1` or `ANY = 255`), echoed in legacy unicast responses.
    pub qtype: u16,
    /// Matched question QCLASS with the `QU` bit cleared (`IN = 1` or `ANY = 255`).
    pub qclass: u16,
    /// True when the query had the Recursion Desired (`RD`, `0x0100`) header bit set.
    pub recursion_desired: bool,
}

/// Handle to a running background `greenlight.local` mDNS responder thread.
///
/// Automatically signals cancellation and joins the thread on [`Drop`].
pub struct MdnsResponderHandle {
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MdnsResponderHandle {
    /// Bind UDP `0.0.0.0:5353` (`SO_REUSEADDR` + `SO_REUSEPORT` + `IP_ADD_MEMBERSHIP` on
    /// `bound_ipv4`) and spawn the `greenlight.local` responder thread.
    pub fn start(bound_ipv4: Ipv4Addr, cancel: Arc<AtomicBool>) -> io::Result<Self> {
        let sock = bind_mdns_v4_socket(bound_ipv4)?;
        let multicast_dest = SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));
        Self::start_on_socket(
            sock,
            bound_ipv4,
            multicast_dest,
            MDNS_STARTUP_ANNOUNCE_INTERVAL,
            cancel,
        )
    }

    /// Spawn the responder loop over an already-bound UDP socket and custom multicast destination.
    ///
    /// Intended for isolated unit tests on ephemeral loopback sockets without touching host port 5353.
    pub fn start_on_socket(
        sock: UdpSocket,
        advertise_ipv4: Ipv4Addr,
        multicast_dest: SocketAddr,
        announce_interval: Duration,
        cancel: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        sock.set_nonblocking(false)?;
        sock.set_read_timeout(Some(MDNS_POLL_SLICE))?;
        let cancel_c = Arc::clone(&cancel);
        let thread = thread::Builder::new()
            .name("gl-setup-mdns".to_string())
            .spawn(move || {
                run_mdns_loop(
                    sock,
                    advertise_ipv4,
                    multicast_dest,
                    announce_interval,
                    cancel_c,
                );
            })?;
        Ok(Self {
            cancel,
            thread: Some(thread),
        })
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|h| h.is_finished())
    }

    pub fn shutdown(mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for MdnsResponderHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn write_greenlight_local_name(dst: &mut [u8]) {
    dst[0] = 10;
    dst[1..11].copy_from_slice(b"greenlight");
    dst[11] = 5;
    dst[12..17].copy_from_slice(b"local");
    dst[17] = 0;
}

fn write_greenlight_local_a_answer(dst: &mut [u8], ipv4: Ipv4Addr, rr_class: u16, ttl_secs: u32) {
    // Owner name: `\x0agreenlight\x05local\x00` (18 B) + TYPE/CLASS/TTL/RDLENGTH/RDATA (14 B) = 32 B
    write_greenlight_local_name(&mut dst[0..18]);
    dst[18..20].copy_from_slice(&DNS_TYPE_A.to_be_bytes());
    dst[20..22].copy_from_slice(&rr_class.to_be_bytes());
    dst[22..26].copy_from_slice(&ttl_secs.to_be_bytes());
    dst[26..28].copy_from_slice(&4u16.to_be_bytes());
    dst[28..32].copy_from_slice(&ipv4.octets());
}

/// Build an authoritative 44-byte RFC 6762 A-record response packet for `greenlight.local`
/// pointing at `ipv4` (`QDCOUNT=0`, `ANCOUNT=1`, TTL 120 s, `AA=1`, cache-flush bit set on `IN`).
pub fn build_mdns_a_response(ipv4: Ipv4Addr, tx_id: u16) -> [u8; MDNS_A_RESPONSE_LEN] {
    let mut pkt = [0u8; MDNS_A_RESPONSE_LEN];
    // DNS Header (12 B): ID, Flags (QR=1, AA=1 -> 0x8400), QDCOUNT=0, ANCOUNT=1, NSCOUNT=0, ARCOUNT=0
    pkt[0..2].copy_from_slice(&tx_id.to_be_bytes());
    pkt[2..4].copy_from_slice(&0x8400u16.to_be_bytes());
    pkt[6..8].copy_from_slice(&1u16.to_be_bytes());
    write_greenlight_local_a_answer(
        &mut pkt[12..44],
        ipv4,
        DNS_CLASS_CACHE_FLUSH_IN,
        MDNS_RECORD_TTL_SECS,
    );
    pkt
}

/// Build a 66-byte RFC 6762 §6.7 legacy unicast A-record response for queries arriving from a
/// non-5353 source port: echoes `query.tx_id`, preserves the `RD` bit, includes the matched
/// Question (`QDCOUNT=1`, `QU` bit cleared), clears the Answer cache-flush bit (`CLASS=IN`), and
/// caps Answer TTL to 10 s so standard unicast stub resolvers accept the reply.
pub fn build_mdns_legacy_unicast_a_response(
    ipv4: Ipv4Addr,
    query: MdnsQueryMatch,
) -> [u8; MDNS_LEGACY_UNICAST_RESPONSE_LEN] {
    let mut pkt = [0u8; MDNS_LEGACY_UNICAST_RESPONSE_LEN];
    let flags = 0x8400u16
        | if query.recursion_desired {
            DNS_FLAG_RD
        } else {
            0
        };
    // DNS Header (12 B): ID, Flags (QR=1, AA=1, RD echoed), QDCOUNT=1, ANCOUNT=1
    pkt[0..2].copy_from_slice(&query.tx_id.to_be_bytes());
    pkt[2..4].copy_from_slice(&flags.to_be_bytes());
    pkt[4..6].copy_from_slice(&1u16.to_be_bytes());
    pkt[6..8].copy_from_slice(&1u16.to_be_bytes());

    // Echoed Question section (22 B at offset 12..34): QNAME + QTYPE + QCLASS (QU cleared)
    write_greenlight_local_name(&mut pkt[12..30]);
    pkt[30..32].copy_from_slice(&query.qtype.to_be_bytes());
    pkt[32..34].copy_from_slice(&(query.qclass & !DNS_CLASS_QU_BIT).to_be_bytes());

    // Answer section (32 B at offset 34..66): A record, CLASS=IN (no cache-flush), TTL=10 s
    write_greenlight_local_a_answer(
        &mut pkt[34..66],
        ipv4,
        DNS_CLASS_IN,
        MDNS_LEGACY_UNICAST_TTL_SECS,
    );
    pkt
}

/// Parse an inbound DNS/mDNS UDP packet and return [`MdnsQueryMatch`] if it is a standard query
/// (`QR=0`, `OPCODE=0`) asking for `greenlight.local` (case-insensitive) with `QTYPE=A` or `ANY`
/// and `QCLASS=IN` or `ANY`.
pub fn parse_mdns_query(pkt: &[u8]) -> Option<MdnsQueryMatch> {
    if pkt.len() < DNS_HEADER_LEN {
        return None;
    }
    let tx_id = u16::from_be_bytes([pkt[0], pkt[1]]);
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    // Ignore responses (QR=1) and non-standard opcodes.
    if (flags & 0xF800) != 0 {
        return None;
    }
    let recursion_desired = (flags & DNS_FLAG_RD) != 0;
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]).min(DNS_MAX_QUESTIONS);
    if qdcount == 0 {
        return None;
    }

    let mut off = DNS_HEADER_LEN;
    let mut matched_q: Option<(u16, u16)> = None;
    let mut any_multicast = false;
    let mut any_unicast = false;

    for _ in 0..qdcount {
        let (is_greenlight, next_off) = match_greenlight_local_name(pkt, off)?;
        off = next_off;
        if off.checked_add(4)? > pkt.len() {
            return None;
        }
        let qtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let qclass_raw = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        off += 4;

        let qu = (qclass_raw & DNS_CLASS_QU_BIT) != 0;
        let qclass = qclass_raw & !DNS_CLASS_QU_BIT;
        if is_greenlight
            && matches!(qtype, DNS_TYPE_A | DNS_TYPE_ANY)
            && matches!(qclass, DNS_CLASS_IN | DNS_CLASS_ANY)
        {
            if matched_q.is_none() {
                matched_q = Some((qtype, qclass));
            }
            if qu {
                any_unicast = true;
            } else {
                any_multicast = true;
            }
        }
    }

    // If multiple matching questions appear in one query and any requests multicast, answer multicast.
    matched_q.map(|(qtype, qclass)| MdnsQueryMatch {
        tx_id,
        unicast_response: any_unicast && !any_multicast,
        qtype,
        qclass,
        recursion_desired,
    })
}

/// Match a wire DNS name at `start` against `greenlight.local` (case-insensitive) while following
/// RFC 1035 compression pointers safely with a strict jump bound.
///
/// Returns `Some((matches_greenlight_local, wire_next_offset))` or `None` on malformed wire data.
fn match_greenlight_local_name(pkt: &[u8], start: usize) -> Option<(bool, usize)> {
    const TARGET: [&[u8]; 2] = [b"greenlight", b"local"];

    let mut cur = start;
    let mut wire_next: Option<usize> = None;
    let mut jumps = 0usize;
    let mut label_idx = 0usize;
    let mut name_matches = true;

    loop {
        let len_byte = *pkt.get(cur)?;
        if len_byte == 0 {
            let end = wire_next.unwrap_or(cur + 1);
            return Some((name_matches && label_idx == TARGET.len(), end));
        }
        match len_byte & 0xC0 {
            0x00 => {
                let len = len_byte as usize;
                let label_start = cur + 1;
                let label_end = label_start.checked_add(len)?;
                let label = pkt.get(label_start..label_end)?;
                if label_idx >= TARGET.len() || !label.eq_ignore_ascii_case(TARGET[label_idx]) {
                    name_matches = false;
                }
                label_idx += 1;
                cur = label_end;
            }
            0xC0 => {
                let b2 = *pkt.get(cur + 1)?;
                let ptr = (((len_byte & 0x3F) as usize) << 8) | (b2 as usize);
                if !(DNS_HEADER_LEN..pkt.len()).contains(&ptr) || jumps >= DNS_MAX_NAME_JUMPS {
                    return None;
                }
                if wire_next.is_none() {
                    wire_next = Some(cur + 2);
                }
                jumps += 1;
                cur = ptr;
            }
            _ => return None,
        }
    }
}

/// Select the destination address, DNS transaction ID, and RFC 6762 §6.7 legacy-unicast flag for
/// replying to a matched query:
/// - Legacy unicast queries (`peer.port() != multicast_dest.port()`): reply unicast to `peer`,
///   echoing `m.tx_id`, with `legacy_unicast = true` (no cache-flush bit, 10 s TTL).
/// - Standard mDNS `QU` queries (`m.unicast_response == true`): reply unicast to `peer` with
///   `ID=0` and `legacy_unicast = false`.
/// - Standard mDNS `QM` queries (`m.unicast_response == false`): reply multicast to `multicast_dest`
///   with `ID=0` and `legacy_unicast = false`.
pub fn choose_mdns_reply_target(
    peer: SocketAddr,
    multicast_dest: SocketAddr,
    m: MdnsQueryMatch,
) -> (SocketAddr, u16, bool) {
    if peer.port() != multicast_dest.port() {
        (peer, m.tx_id, true)
    } else if m.unicast_response {
        (peer, 0, false)
    } else {
        (multicast_dest, 0, false)
    }
}

fn run_mdns_loop(
    sock: UdpSocket,
    advertise_ipv4: Ipv4Addr,
    multicast_dest: SocketAddr,
    announce_interval: Duration,
    cancel: Arc<AtomicBool>,
) {
    let announce_pkt = build_mdns_a_response(advertise_ipv4, 0);
    let mut logged_tx_err = false;
    let mut logged_rx_err = false;

    if !cancel.load(Ordering::Acquire)
        && let Err(e) = sock.send_to(&announce_pkt, multicast_dest)
    {
        eprintln!("COMPANION_MDNS_TX_WARN: dest={multicast_dest} err={e}");
        logged_tx_err = true;
    }

    let mut announces_left = MDNS_STARTUP_ANNOUNCE_COUNT.saturating_sub(1);
    let mut next_announce = (announces_left > 0).then(|| Instant::now() + announce_interval);
    let mut buf = [0u8; MDNS_MAX_PACKET_BYTES];

    while !cancel.load(Ordering::Acquire) {
        if let Some(due) = next_announce
            && Instant::now() >= due
        {
            if let Err(e) = sock.send_to(&announce_pkt, multicast_dest)
                && !logged_tx_err
            {
                eprintln!("COMPANION_MDNS_TX_WARN: dest={multicast_dest} err={e}");
                logged_tx_err = true;
            }
            announces_left -= 1;
            next_announce = (announces_left > 0).then(|| Instant::now() + announce_interval);
        }

        match sock.recv_from(&mut buf) {
            Ok((len, peer)) => {
                if let Some(m) = parse_mdns_query(&buf[..len]) {
                    let (dest, tx_id, legacy_unicast) =
                        choose_mdns_reply_target(peer, multicast_dest, m);
                    let send_res = if legacy_unicast {
                        let resp = build_mdns_legacy_unicast_a_response(advertise_ipv4, m);
                        sock.send_to(&resp, dest)
                    } else {
                        let resp = build_mdns_a_response(advertise_ipv4, tx_id);
                        sock.send_to(&resp, dest)
                    };
                    if let Err(e) = send_res
                        && !logged_tx_err
                    {
                        eprintln!("COMPANION_MDNS_TX_WARN: dest={dest} err={e}");
                        logged_tx_err = true;
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(e) => {
                if !logged_rx_err {
                    eprintln!("COMPANION_MDNS_RX_WARN: err={e}");
                    logged_rx_err = true;
                }
                thread::sleep(MDNS_POLL_SLICE);
            }
        }
    }
}

fn bind_mdns_v4_socket(bound_ipv4: Ipv4Addr) -> io::Result<UdpSocket> {
    #[cfg(target_os = "linux")]
    let sock_type = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let sock_type = libc::SOCK_DGRAM;

    // SAFETY: Standard POSIX AF_INET UDP socket creation; return value checked immediately.
    let fd = unsafe { libc::socket(libc::AF_INET, sock_type, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by `libc::socket` (>= 0) and is exclusively owned here.
    let sock = unsafe { UdpSocket::from_raw_fd(fd) };

    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: `sock` owns a valid file descriptor; setting `FD_CLOEXEC` is standard POSIX.
        let rc = unsafe { libc::fcntl(sock.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }

    let one: libc::c_int = 1;
    let int_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    for opt in [libc::SO_REUSEADDR, libc::SO_REUSEPORT] {
        // SAFETY: `sock` owns a valid socket fd; `&one` points to a live `c_int` of size `int_len`.
        let rc = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                opt,
                (&raw const one).cast(),
                int_len,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }

    // Bind `0.0.0.0:5353` so Linux and macOS deliver multicast traffic addressed to `224.0.0.251:5353`.
    // SAFETY: `libc::sockaddr_in` is a plain C struct safe to zero-initialize before setting fields.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd"))]
    {
        addr.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    }
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = MDNS_PORT.to_be();
    addr.sin_addr = libc::in_addr { s_addr: 0 };

    // SAFETY: `addr` is a properly initialized `sockaddr_in` passed with its exact byte length.
    let rc = unsafe {
        libc::bind(
            sock.as_raw_fd(),
            (&raw const addr).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }

    // Join `224.0.0.251` strictly on `bound_ipv4`, send outbound multicast via `bound_ipv4`, TTL=255.
    #[cfg(target_os = "linux")]
    {
        // Restrict Linux multicast reception strictly to groups/interfaces joined by this socket
        // so unrelated multicast queries on `eth0` or `wlan1` do not leak into the AP responder.
        let zero: libc::c_int = 0;
        // SAFETY: `sock` owns a valid AF_INET fd; `&zero` points to a live `c_int` of `int_len`.
        let _ = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_ALL,
                (&raw const zero).cast(),
                int_len,
            )
        };
    }
    sock.join_multicast_v4(&MDNS_MULTICAST_V4, &bound_ipv4)?;
    sock.set_multicast_ttl_v4(255)?;

    let iface_addr = libc::in_addr {
        s_addr: u32::from(bound_ipv4).to_be(),
    };
    // SAFETY: `iface_addr` is a properly aligned live `libc::in_addr` with exact byte length.
    let rc = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            (&raw const iface_addr).cast(),
            std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(sock)
}
