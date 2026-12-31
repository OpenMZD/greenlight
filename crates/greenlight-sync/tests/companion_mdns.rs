// SPDX-License-Identifier: GPL-3.0-or-later
//! Isolated unit and UDP loopback integration tests for the pure-Rust RFC 6762
//! `greenlight.local` mDNS A-record responder and Companion URL / Host-header handling.
//!
//! All live UDP socket tests bind strictly to ephemeral `127.0.0.1:0` sockets and never touch
//! host UDP port 5353.

mod common;

use greenlight_sync::{
    CARPLAY_AP_IP, COMPANION_MDNS_HOSTNAME, COMPANION_MDNS_URL, DEFAULT_SETUP_SERVER_PORT,
    MDNS_A_RESPONSE_LEN, MDNS_LEGACY_UNICAST_RESPONSE_LEN, MDNS_LEGACY_UNICAST_TTL_SECS,
    MDNS_MULTICAST_V4, MDNS_PORT, MDNS_RECORD_TTL_SECS, MdnsQueryMatch, MdnsResponderHandle,
    SetupServerConfig, SetupServerHandle, build_mdns_a_response,
    build_mdns_legacy_unicast_a_response, choose_mdns_reply_target, format_companion_setup_url,
    parse_mdns_query,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn build_dns_query_with_flags(
    tx_id: u16,
    flags: u16,
    labels: &[&[u8]],
    qtype: u16,
    qclass: u16,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&tx_id.to_be_bytes());
    pkt.extend_from_slice(&flags.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    for label in labels {
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label);
    }
    pkt.push(0);
    pkt.extend_from_slice(&qtype.to_be_bytes());
    pkt.extend_from_slice(&qclass.to_be_bytes());
    pkt
}

fn build_dns_query(tx_id: u16, labels: &[&[u8]], qtype: u16, qclass: u16) -> Vec<u8> {
    build_dns_query_with_flags(tx_id, 0x0000, labels, qtype, qclass)
}

fn raw_http(addr: SocketAddr, req: &[u8]) -> u16 {
    common::raw_http_exchange_bytes(addr, req, Duration::from_secs(2), false).0
}

#[test]
fn mdns_standard_a_response_and_reply_targets_obey_rfc6762() {
    let ap_ip = CARPLAY_AP_IP;
    let pkt = build_mdns_a_response(ap_ip, 0);
    assert_eq!(pkt.len(), MDNS_A_RESPONSE_LEN);
    // Header: ID=0, QR=1 AA=1 (0x8400), QDCOUNT=0, ANCOUNT=1, NSCOUNT=0, ARCOUNT=0
    assert_eq!(&pkt[0..2], &[0x00, 0x00]);
    assert_eq!(&pkt[2..4], &[0x84, 0x00]);
    assert_eq!(&pkt[4..6], &[0x00, 0x00]);
    assert_eq!(&pkt[6..8], &[0x00, 0x01]);
    assert_eq!(&pkt[8..12], &[0x00, 0x00, 0x00, 0x00]);
    // Owner name: \x0agreenlight\x05local\x00
    assert_eq!(&pkt[12..30], b"\x0agreenlight\x05local\x00");
    // TYPE=A (1), CLASS=IN|CACHE_FLUSH (0x8001), TTL=120 s, RDLENGTH=4, RDATA=192.168.100.1
    assert_eq!(&pkt[30..32], &[0x00, 0x01]);
    assert_eq!(&pkt[32..34], &[0x80, 0x01]);
    assert_eq!(
        u32::from_be_bytes([pkt[34], pkt[35], pkt[36], pkt[37]]),
        MDNS_RECORD_TTL_SECS
    );
    assert_eq!(&pkt[38..40], &[0x00, 0x04]);
    assert_eq!(&pkt[40..44], &ap_ip.octets());
    assert_eq!(parse_mdns_query(&pkt), None);

    // Target selection distinguishes standard QM (multicast), standard QU (unicast ID=0), and
    // RFC 6762 §6.7 legacy unicast (ephemeral source port).
    let mcast_dest = SocketAddr::new(IpAddr::V4(MDNS_MULTICAST_V4), MDNS_PORT);
    let ios_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 100, 2)), MDNS_PORT);
    let legacy_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 100, 2)), 54321);
    assert_eq!(
        choose_mdns_reply_target(
            ios_peer,
            mcast_dest,
            MdnsQueryMatch {
                tx_id: 0x1234,
                unicast_response: false,
                qtype: 1,
                qclass: 1,
                recursion_desired: false,
            }
        ),
        (mcast_dest, 0, false)
    );
    assert_eq!(
        choose_mdns_reply_target(
            ios_peer,
            mcast_dest,
            MdnsQueryMatch {
                tx_id: 0x1234,
                unicast_response: true,
                qtype: 1,
                qclass: 1,
                recursion_desired: false,
            }
        ),
        (ios_peer, 0, false)
    );
    assert_eq!(
        choose_mdns_reply_target(
            legacy_peer,
            mcast_dest,
            MdnsQueryMatch {
                tx_id: 0xBEEF,
                unicast_response: false,
                qtype: 1,
                qclass: 1,
                recursion_desired: true,
            }
        ),
        (legacy_peer, 0xBEEF, true)
    );
}

#[test]
fn mdns_legacy_unicast_a_response_echoes_question_rd_and_10s_ttl() {
    let ap_ip = CARPLAY_AP_IP;
    // RFC 6762 §6.7 legacy unicast response: echoes tx_id, preserves RD, sets QDCOUNT=1 with
    // echoed Question (QU bit cleared), ANCOUNT=1 with CLASS=IN (no cache-flush), and TTL=10 s.
    let legacy_a_rd = build_mdns_legacy_unicast_a_response(
        ap_ip,
        MdnsQueryMatch {
            tx_id: 0xBEEF,
            unicast_response: false,
            qtype: 1,
            qclass: 0x8001, // QU bit must be cleared in echoed QCLASS
            recursion_desired: true,
        },
    );
    assert_eq!(legacy_a_rd.len(), MDNS_LEGACY_UNICAST_RESPONSE_LEN);
    assert_eq!(&legacy_a_rd[0..2], &[0xBE, 0xEF]);
    assert_eq!(&legacy_a_rd[2..4], &[0x85, 0x00]); // QR=1, AA=1, RD=1
    assert_eq!(&legacy_a_rd[4..6], &[0x00, 0x01]); // QDCOUNT=1
    assert_eq!(&legacy_a_rd[6..8], &[0x00, 0x01]); // ANCOUNT=1
    assert_eq!(&legacy_a_rd[8..12], &[0x00, 0x00, 0x00, 0x00]);
    assert_eq!(&legacy_a_rd[12..30], b"\x0agreenlight\x05local\x00");
    assert_eq!(&legacy_a_rd[30..32], &[0x00, 0x01]); // QTYPE=A
    assert_eq!(&legacy_a_rd[32..34], &[0x00, 0x01]); // QCLASS=IN (QU cleared)
    assert_eq!(&legacy_a_rd[34..52], b"\x0agreenlight\x05local\x00");
    assert_eq!(&legacy_a_rd[52..54], &[0x00, 0x01]); // Answer TYPE=A
    assert_eq!(&legacy_a_rd[54..56], &[0x00, 0x01]); // Answer CLASS=IN (no cache-flush)
    assert_eq!(
        u32::from_be_bytes([
            legacy_a_rd[56],
            legacy_a_rd[57],
            legacy_a_rd[58],
            legacy_a_rd[59]
        ]),
        MDNS_LEGACY_UNICAST_TTL_SECS
    );
    assert_eq!(&legacy_a_rd[60..62], &[0x00, 0x04]);
    assert_eq!(&legacy_a_rd[62..66], &ap_ip.octets());
    assert_eq!(parse_mdns_query(&legacy_a_rd), None);

    let legacy_any_nord = build_mdns_legacy_unicast_a_response(
        ap_ip,
        MdnsQueryMatch {
            tx_id: 0xCAFE,
            unicast_response: true,
            qtype: 255,
            qclass: 1,
            recursion_desired: false,
        },
    );
    assert_eq!(&legacy_any_nord[2..4], &[0x84, 0x00]); // QR=1, AA=1, RD=0
    assert_eq!(&legacy_any_nord[4..6], &[0x00, 0x01]); // QDCOUNT=1
    assert_eq!(&legacy_any_nord[30..32], &[0x00, 0xFF]); // Echoed QTYPE=ANY
    assert_eq!(&legacy_any_nord[32..34], &[0x00, 0x01]); // Echoed QCLASS=IN
    assert_eq!(&legacy_any_nord[52..54], &[0x00, 0x01]); // Answer TYPE=A
}

#[test]
fn mdns_query_parser_handles_case_compression_rd_and_malformed_packets() {
    // Case-insensitive A and ANY queries with QM (0x0001), QU (0x8001), and RD flag tracking.
    let q_qm = build_dns_query_with_flags(0x1234, 0x0100, &[b"greenlight", b"local"], 1, 0x0001);
    assert_eq!(
        parse_mdns_query(&q_qm),
        Some(MdnsQueryMatch {
            tx_id: 0x1234,
            unicast_response: false,
            qtype: 1,
            qclass: 1,
            recursion_desired: true,
        })
    );
    let q_qu = build_dns_query(0x5678, &[b"GrEeNlIgHt", b"LoCaL"], 255, 0x8001);
    assert_eq!(
        parse_mdns_query(&q_qu),
        Some(MdnsQueryMatch {
            tx_id: 0x5678,
            unicast_response: true,
            qtype: 255,
            qclass: 1,
            recursion_desired: false,
        })
    );
    let q_upper_any_class = build_dns_query(0, &[b"GREENLIGHT", b"LOCAL"], 1, 0x00FF);
    assert_eq!(
        parse_mdns_query(&q_upper_any_class),
        Some(MdnsQueryMatch {
            tx_id: 0,
            unicast_response: false,
            qtype: 1,
            qclass: 255,
            recursion_desired: false,
        })
    );

    // Non-matching names and record types are ignored cleanly.
    assert_eq!(
        parse_mdns_query(&build_dns_query(1, &[b"greenlight", b"local"], 28, 1)), // AAAA
        None
    );
    assert_eq!(
        parse_mdns_query(&build_dns_query(1, &[b"other", b"local"], 1, 1)),
        None
    );
    assert_eq!(
        parse_mdns_query(&build_dns_query(
            1,
            &[b"sub", b"greenlight", b"local"],
            1,
            1
        )),
        None
    );

    // Multi-question packet with RFC 1035 compression pointer to `.local` in question #2.
    let mut compressed = Vec::new();
    compressed.extend_from_slice(&0x0000u16.to_be_bytes());
    compressed.extend_from_slice(&0x0000u16.to_be_bytes());
    compressed.extend_from_slice(&2u16.to_be_bytes()); // QDCOUNT=2
    compressed.extend_from_slice(&[0u8; 6]);
    // Q1 at offset 12: other.local (offset 18 is `\x05local\x00`), QTYPE=PTR(12), QCLASS=IN(1)
    compressed.extend_from_slice(b"\x05other\x05local\x00");
    compressed.extend_from_slice(&12u16.to_be_bytes());
    compressed.extend_from_slice(&1u16.to_be_bytes());
    // Q2: `\x0agreenlight` + pointer to offset 18 (0xC0, 0x12), QTYPE=A(1), QCLASS=QU|IN(0x8001)
    compressed.extend_from_slice(b"\x0agreenlight\xc0\x12");
    compressed.extend_from_slice(&1u16.to_be_bytes());
    compressed.extend_from_slice(&0x8001u16.to_be_bytes());
    assert_eq!(
        parse_mdns_query(&compressed),
        Some(MdnsQueryMatch {
            tx_id: 0,
            unicast_response: true,
            qtype: 1,
            qclass: 1,
            recursion_desired: false,
        })
    );

    // Multi-question iOS-style query bundling HTTPS (65) + AAAA (28) + A (1) + EDNS0 OPT record.
    let mut ios_bundle = Vec::new();
    ios_bundle.extend_from_slice(&0u16.to_be_bytes()); // ID=0
    ios_bundle.extend_from_slice(&0u16.to_be_bytes()); // Flags=0
    ios_bundle.extend_from_slice(&3u16.to_be_bytes()); // QDCOUNT=3
    ios_bundle.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    ios_bundle.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    ios_bundle.extend_from_slice(&1u16.to_be_bytes()); // ARCOUNT=1 (OPT)
    ios_bundle.extend_from_slice(b"\x0agreenlight\x05local\x00\x00\x41\x00\x01"); // HTTPS (65)
    ios_bundle.extend_from_slice(b"\xc0\x0c\x00\x1c\x00\x01"); // AAAA (28)
    ios_bundle.extend_from_slice(b"\xc0\x0c\x00\x01\x80\x01"); // A (1), QU
    ios_bundle.extend_from_slice(b"\x00\x00\x29\x05\xa0\x00\x00\x00\x00\x00\x00"); // EDNS0 OPT
    assert_eq!(
        parse_mdns_query(&ios_bundle),
        Some(MdnsQueryMatch {
            tx_id: 0,
            unicast_response: true,
            qtype: 1,
            qclass: 1,
            recursion_desired: false,
        })
    );

    // Cyclic compression pointer, header-targeted pointer, & truncated packets must fail closed.
    let mut cyclic = vec![0u8; 12];
    cyclic[5] = 1; // QDCOUNT=1
    cyclic.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
    assert_eq!(parse_mdns_query(&cyclic), None);
    let mut header_ptr = vec![0u8; 12];
    header_ptr[5] = 1; // QDCOUNT=1
    header_ptr.extend_from_slice(&[0xC0, 0x04, 0x00, 0x01, 0x00, 0x01]);
    assert_eq!(parse_mdns_query(&header_ptr), None);
    assert_eq!(parse_mdns_query(&[0u8; 5]), None);
}

#[test]
fn mdns_responder_announces_answers_qm_qu_and_cancels_cleanly_on_ephemeral_sockets() {
    let responder_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let responder_addr = responder_sock.local_addr().unwrap();
    let mcast_sink = UdpSocket::bind("127.0.0.1:0").unwrap();
    mcast_sink
        .set_read_timeout(Some(Duration::from_millis(800)))
        .unwrap();
    let mcast_addr = mcast_sink.local_addr().unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let handle = MdnsResponderHandle::start_on_socket(
        responder_sock,
        CARPLAY_AP_IP,
        mcast_addr,
        Duration::from_millis(80),
        Arc::clone(&cancel),
    )
    .unwrap();

    let expected_mcast_pkt = build_mdns_a_response(CARPLAY_AP_IP, 0);

    // 1. Two unsolicited startup announcements arrive on mcast_sink.
    let mut buf = [0u8; 256];
    let (n1, _) = mcast_sink.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n1], &expected_mcast_pkt);
    let t_first = Instant::now();
    let (n2, _) = mcast_sink.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n2], &expected_mcast_pkt);
    assert!(t_first.elapsed() >= Duration::from_millis(50));

    // 2. QM query (from mcast_sink port == mcast_addr.port(), QU=0) replies to mcast_sink with ID=0.
    let q_qm = build_dns_query(0x4242, &[b"GREENLIGHT", b"LOCAL"], 1, 0x0001);
    mcast_sink.send_to(&q_qm, responder_addr).unwrap();
    let (n_qm, _) = mcast_sink.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n_qm], &expected_mcast_pkt);

    // 3. Legacy unicast queries from an ephemeral port reply directly to the client with echoed
    //    tx_id, RD flag, QDCOUNT=1 echoed Question (QU cleared), CLASS=IN Answer, and 10 s TTL.
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let q_legacy_a_rd =
        build_dns_query_with_flags(0x1337, 0x0100, &[b"greenlight", b"local"], 1, 0x0001);
    client.send_to(&q_legacy_a_rd, responder_addr).unwrap();
    let (n_a, _) = client.recv_from(&mut buf).unwrap();
    assert_eq!(
        &buf[..n_a],
        &build_mdns_legacy_unicast_a_response(
            CARPLAY_AP_IP,
            MdnsQueryMatch {
                tx_id: 0x1337,
                unicast_response: false,
                qtype: 1,
                qclass: 1,
                recursion_desired: true,
            }
        )
    );
    let q_legacy_any = build_dns_query(0xBEEF, &[b"greenlight", b"local"], 255, 0x8001);
    client.send_to(&q_legacy_any, responder_addr).unwrap();
    let (n_any, _) = client.recv_from(&mut buf).unwrap();
    assert_eq!(
        &buf[..n_any],
        &build_mdns_legacy_unicast_a_response(
            CARPLAY_AP_IP,
            MdnsQueryMatch {
                tx_id: 0xBEEF,
                unicast_response: true,
                qtype: 255,
                qclass: 1,
                recursion_desired: false,
            }
        )
    );

    // 4. Non-matching query produces zero reply on client or mcast_sink.
    let q_other = build_dns_query(0x1111, &[b"other", b"local"], 1, 0x8001);
    client.send_to(&q_other, responder_addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(80)))
        .unwrap();
    assert!(client.recv_from(&mut buf).is_err());

    handle.shutdown();

    // 5. Cancellation during startup announce interval interrupts immediately without 2nd announce.
    let resp2 = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sink2 = UdpSocket::bind("127.0.0.1:0").unwrap();
    sink2
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let sink2_addr = sink2.local_addr().unwrap();
    let cancel2 = Arc::new(AtomicBool::new(false));
    let h2 = MdnsResponderHandle::start_on_socket(
        resp2,
        CARPLAY_AP_IP,
        sink2_addr,
        Duration::from_secs(2),
        Arc::clone(&cancel2),
    )
    .unwrap();
    let (n_init, _) = sink2.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n_init], &expected_mcast_pkt);
    let stop_start = Instant::now();
    h2.shutdown();
    assert!(
        stop_start.elapsed() < Duration::from_millis(250),
        "mDNS responder shutdown must interrupt announce delay promptly"
    );
}

#[test]
fn companion_setup_url_uses_greenlight_local_on_ap_port80_and_host_check_accepts_both() {
    assert_eq!(COMPANION_MDNS_HOSTNAME, "greenlight.local");
    assert_eq!(COMPANION_MDNS_URL, "HTTP://GREENLIGHT.LOCAL");
    assert_eq!(COMPANION_MDNS_URL.len(), 23);

    let ap_port80 = SocketAddr::new(IpAddr::V4(CARPLAY_AP_IP), DEFAULT_SETUP_SERVER_PORT);
    assert_eq!(
        format_companion_setup_url(ap_port80, true),
        "HTTP://GREENLIGHT.LOCAL"
    );
    assert_eq!(
        format_companion_setup_url(ap_port80, false),
        "HTTP://192.168.100.1"
    );
    let sim_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8790);
    assert_eq!(
        format_companion_setup_url(sim_addr, true),
        "HTTP://127.0.0.1:8790"
    );

    // Ephemeral loopback test server never starts host UDP 5353 mDNS and accepts both
    // `greenlight.local` (including trailing dot) and `192.168.100.1` Host/Origin headers.
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    assert!(!srv.mdns_active());
    let addr = srv.bind_addr();
    let p = addr.port();
    assert_eq!(srv.setup_url(), format!("HTTP://{addr}"));

    for ok_host in [
        format!("greenlight.local:{p}"),
        format!("GREENLIGHT.LOCAL.:{p}"),
        format!("192.168.100.1:{p}"),
    ] {
        let st = raw_http(
            addr,
            format!("GET /api/state HTTP/1.1\r\nHost: {ok_host}\r\n\r\n").as_bytes(),
        );
        assert_eq!(st, 200, "Host {ok_host} must be accepted");
    }

    let st_origin_ok = raw_http(
        addr,
        format!(
            "POST /api/settings HTTP/1.1\r\nHost: greenlight.local:{p}\r\nOrigin: http://greenlight.local:{p}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        )
        .as_bytes(),
    );
    assert_eq!(st_origin_ok, 200);

    let st_evil = raw_http(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: greenlight.local.evil.com:{p}\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(st_evil, 403);

    srv.shutdown();
}
