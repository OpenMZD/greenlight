// SPDX-License-Identifier: GPL-3.0-or-later
//! RFC 6762 `greenlight.local` mDNS A-record responder (`simple-dns` wire codec over a bounded
//! single-interface UDP socket) for the parked Kodo Companion.
//!
//! Answers IPv4 multicast (`224.0.0.251:5353`) and unicast DNS queries (`QR=0`, `QTYPE=A` or
//! `ANY`) for `greenlight.local` (case-insensitive) with a 44-byte RFC 6762 A record pointing at
//! the bound CarPlay SoftAP IPv4 address (`192.168.100.1`, TTL 120 s, cache-flush bit set).
//!
//! Binds `0.0.0.0:5353` with `SO_REUSEADDR` + `SO_REUSEPORT` and joins `224.0.0.251` strictly on
//! the bound AP IPv4 (`IP_ADD_MEMBERSHIP` + `IP_MULTICAST_IF`) so it coexists cleanly with
//! `cprxd`'s UDP 5353 AirPlay responder on `wlan0`. Startup bind failures are strictly fail-open.

use simple_dns::rdata::{A, RData};
use simple_dns::{
    CLASS, Name, OPCODE, Packet, PacketFlag, QCLASS, QTYPE, Question, ResourceRecord, TYPE,
};
use std::io::{self, Cursor, ErrorKind};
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

/// Build an authoritative 44-byte RFC 6762 A-record response packet for `greenlight.local`
/// pointing at `ipv4` (`QDCOUNT=0`, `ANCOUNT=1`, TTL 120 s, `AA=1`, cache-flush bit set on `IN`).
pub fn build_mdns_a_response(ipv4: Ipv4Addr, tx_id: u16) -> [u8; MDNS_A_RESPONSE_LEN] {
    let mut pkt = Packet::new_reply(tx_id);
    pkt.set_flags(PacketFlag::AUTHORITATIVE_ANSWER);
    pkt.answers.push(
        ResourceRecord::new(
            Name::new_unchecked(COMPANION_MDNS_HOSTNAME),
            CLASS::IN,
            MDNS_RECORD_TTL_SECS,
            RData::A(A {
                address: u32::from(ipv4),
            }),
        )
        .with_cache_flush(true),
    );
    let mut out = Cursor::new([0u8; MDNS_A_RESPONSE_LEN]);
    pkt.write_to(&mut out)
        .expect("fixed greenlight.local A-record mDNS response encoding is infallible");
    debug_assert_eq!(out.position() as usize, MDNS_A_RESPONSE_LEN);
    out.into_inner()
}

/// Build a 66-byte RFC 6762 §6.7 legacy unicast A-record response for queries arriving from a
/// non-5353 source port: echoes `query.tx_id`, preserves the `RD` bit, includes the matched
/// Question (`QDCOUNT=1`, `QU` bit cleared), clears the Answer cache-flush bit (`CLASS=IN`), and
/// caps Answer TTL to 10 s so standard unicast stub resolvers accept the reply.
pub fn build_mdns_legacy_unicast_a_response(
    ipv4: Ipv4Addr,
    query: MdnsQueryMatch,
) -> [u8; MDNS_LEGACY_UNICAST_RESPONSE_LEN] {
    let mut pkt = Packet::new_reply(query.tx_id);
    pkt.set_flags(PacketFlag::AUTHORITATIVE_ANSWER);
    if query.recursion_desired {
        pkt.set_flags(PacketFlag::RECURSION_DESIRED);
    }
    let name = Name::new_unchecked(COMPANION_MDNS_HOSTNAME);
    let qtype = QTYPE::try_from(query.qtype).unwrap_or(QTYPE::TYPE(TYPE::A));
    let qclass = QCLASS::try_from(query.qclass & 0x7FFF).unwrap_or(QCLASS::CLASS(CLASS::IN));
    pkt.questions
        .push(Question::new(name.clone(), qtype, qclass, false));
    pkt.answers.push(ResourceRecord::new(
        name,
        CLASS::IN,
        MDNS_LEGACY_UNICAST_TTL_SECS,
        RData::A(A {
            address: u32::from(ipv4),
        }),
    ));
    let mut out = Cursor::new([0u8; MDNS_LEGACY_UNICAST_RESPONSE_LEN]);
    pkt.write_to(&mut out)
        .expect("fixed greenlight.local legacy unicast mDNS response encoding is infallible");
    debug_assert_eq!(out.position() as usize, MDNS_LEGACY_UNICAST_RESPONSE_LEN);
    out.into_inner()
}

/// Parse an inbound DNS/mDNS UDP packet via `simple-dns` and return [`MdnsQueryMatch`] if it is a
/// standard query (`QR=0`, `OPCODE=0`) asking for `greenlight.local` (case-insensitive) with
/// `QTYPE=A` or `ANY` and `QCLASS=IN` or `ANY`.
pub fn parse_mdns_query(pkt: &[u8]) -> Option<MdnsQueryMatch> {
    let packet = Packet::parse(pkt).ok()?;
    if packet.has_flags(PacketFlag::RESPONSE)
        || packet.opcode() != OPCODE::StandardQuery
        || packet.questions.is_empty()
    {
        return None;
    }

    let target = Name::new_unchecked(COMPANION_MDNS_HOSTNAME);
    let mut matched_q: Option<(u16, u16)> = None;
    let mut any_multicast = false;
    let mut any_unicast = false;

    for q in &packet.questions {
        if q.qname == target
            && matches!(q.qtype, QTYPE::TYPE(TYPE::A) | QTYPE::ANY)
            && matches!(q.qclass, QCLASS::CLASS(CLASS::IN) | QCLASS::ANY)
        {
            if matched_q.is_none() {
                matched_q = Some((u16::from(q.qtype), u16::from(q.qclass)));
            }
            if q.unicast_response {
                any_unicast = true;
            } else {
                any_multicast = true;
            }
        }
    }

    // If multiple matching questions appear in one query and any requests multicast, answer multicast.
    matched_q.map(|(qtype, qclass)| MdnsQueryMatch {
        tx_id: packet.id(),
        unicast_response: any_unicast && !any_multicast,
        qtype,
        qclass,
        recursion_desired: packet.has_flags(PacketFlag::RECURSION_DESIRED),
    })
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
