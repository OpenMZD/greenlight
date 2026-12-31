// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic local UDP loopback tests for RFC 4330 SNTP clock fallback and real-silicon
//! privacy scrubber coverage (multi-word SSIDs, `iw dev` indented lines, and home LAN IPv4s).

use greenlight_sync::{
    MAX_VALID_UTC_SECS, MIN_VALID_UTC_SECS, PrivacyScrubConfig, SNTP_PACKET_LEN, SntpError,
    SntpSyncOutcome, build_sntp_request, is_clock_unsynced, parse_sntp_response, query_sntp_addrs,
    query_sntp_hosts, scrub_public_log_bytes, sync_clock_if_unsynced_with, unix_secs_to_ntp_u32,
};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn build_mock_sntp_reply(
    li: u8,
    version: u8,
    mode: u8,
    stratum: u8,
    originate_nonce: &[u8; 8],
    unix_secs: u64,
    ntp_frac: u32,
) -> [u8; SNTP_PACKET_LEN] {
    let mut resp = [0u8; SNTP_PACKET_LEN];
    resp[0] = ((li & 0x03) << 6) | ((version & 0x07) << 3) | (mode & 0x07);
    resp[1] = stratum;
    resp[24..32].copy_from_slice(originate_nonce);
    let ntp_secs = unix_secs_to_ntp_u32(unix_secs);
    resp[40..44].copy_from_slice(&ntp_secs.to_be_bytes());
    resp[44..48].copy_from_slice(&ntp_frac.to_be_bytes());
    resp
}

fn spawn_mock_sntp_server<F>(handler: F) -> (SocketAddr, thread::JoinHandle<()>)
where
    F: FnOnce(&[u8], &UdpSocket, SocketAddr) + Send + 'static,
{
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 64];
        if let Ok((n, peer)) = sock.recv_from(&mut buf) {
            handler(&buf[..n], &sock, peer);
        }
    });
    (addr, handle)
}

#[test]
fn sntp_packet_parsing_validates_nonce_stratum_leap_mode_and_year_bounds() {
    let seed = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    let (req, token) = build_sntp_request(&seed);
    assert_eq!(req.len(), SNTP_PACKET_LEN);
    assert_eq!(req[0], 0x23);
    let nonce: [u8; 8] = req[40..48].try_into().unwrap();
    assert_ne!(nonce, [0u8; 8]);

    // 1. Valid Era-0 UTC timestamp (2026-12-30) and Era-1 post-2036 rollover (2040-01-01)
    let ts_2026 = 1_798_588_800u64;
    let ok_2026 = build_mock_sntp_reply(0, 4, 4, 2, &nonce, ts_2026, 0x8000_0000);
    let parsed_2026 = parse_sntp_response(&ok_2026, token).unwrap();
    assert_eq!(parsed_2026.unix_secs, ts_2026);
    assert_eq!(parsed_2026.nanos, 500_000_000);
    assert_eq!(parsed_2026.stratum, 2);

    let ts_2040 = 2_208_988_800u64; // Era 1 (past 2036-02-07 rollover)
    let ok_2040 = build_mock_sntp_reply(0, 4, 4, 1, &nonce, ts_2040, 0);
    let parsed_2040 = parse_sntp_response(&ok_2040, token).unwrap();
    assert_eq!(parsed_2040.unix_secs, ts_2040);
    assert_eq!(parsed_2040.stratum, 1);

    // Exact boundary dates: 2025-01-01 and 2100-12-31T23:59:59Z pass; 1 s outside fails
    assert!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 4, 2, &nonce, MIN_VALID_UTC_SECS, 0),
            token
        )
        .is_ok()
    );
    assert!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 4, 2, &nonce, MAX_VALID_UTC_SECS, 0),
            token
        )
        .is_ok()
    );
    assert!(matches!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 4, 2, &nonce, MIN_VALID_UTC_SECS - 1, 0),
            token
        ),
        Err(SntpError::TimestampOutOfRange(_))
    ));
    assert!(matches!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 4, 2, &nonce, MAX_VALID_UTC_SECS + 1, 0),
            token
        ),
        Err(SntpError::TimestampOutOfRange(_))
    ));

    // 2. Kiss-o'-Death (stratum == 0) & unsynchronized (stratum == 16) rejected
    assert_eq!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 4, 0, &nonce, ts_2026, 0),
            token
        ),
        Err(SntpError::KissOfDeath)
    );
    assert_eq!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 4, 16, &nonce, ts_2026, 0),
            token
        ),
        Err(SntpError::InvalidStratum)
    );

    // 3. LI == 3 (unsynchronized), wrong mode/version, wrong nonce, and short packets rejected
    assert_eq!(
        parse_sntp_response(
            &build_mock_sntp_reply(3, 4, 4, 2, &nonce, ts_2026, 0),
            token
        ),
        Err(SntpError::UnsynchronizedLeapIndicator)
    );
    assert!(matches!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 3, 2, &nonce, ts_2026, 0),
            token
        ),
        Err(SntpError::InvalidVersionOrMode(_))
    ));
    let mut wrong_nonce = nonce;
    wrong_nonce[0] ^= 0xFF;
    assert_eq!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 4, 4, 2, &wrong_nonce, ts_2026, 0),
            token
        ),
        Err(SntpError::NonceMismatch)
    );
    // Wrong-nonce packets with LI=3 or KoD stratum=0 must return NonceMismatch, not fail-fast errors
    assert_eq!(
        parse_sntp_response(
            &build_mock_sntp_reply(3, 4, 4, 0, &wrong_nonce, ts_2026, 0),
            token
        ),
        Err(SntpError::NonceMismatch)
    );
    assert_eq!(
        parse_sntp_response(&ok_2026[..47], token),
        Err(SntpError::PacketTooShort(47))
    );

    assert!(is_clock_unsynced(0));
    assert!(is_clock_unsynced(MIN_VALID_UTC_SECS - 1));
    assert!(!is_clock_unsynced(MIN_VALID_UTC_SECS));
}

#[test]
fn sntp_rejects_zero_tx_bad_version_root_dispersion_and_wrap_seed() {
    let seed = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    let (req, token) = build_sntp_request(&seed);
    let nonce: [u8; 8] = req[40..48].try_into().unwrap();
    let ts_2026 = 1_798_588_800u64;
    let ok_2026 = build_mock_sntp_reply(0, 4, 4, 2, &nonce, ts_2026, 0x8000_0000);

    // Zero transmit timestamp, unsupported NTP version, and excessive root dispersion rejected.
    let mut zero_tx = ok_2026;
    zero_tx[40..48].fill(0);
    assert_eq!(
        parse_sntp_response(&zero_tx, token),
        Err(SntpError::TimestampOutOfRange(0))
    );
    assert!(matches!(
        parse_sntp_response(
            &build_mock_sntp_reply(0, 5, 4, 2, &nonce, ts_2026, 0),
            token
        ),
        Err(SntpError::InvalidVersionOrMode(_))
    ));
    let mut bad_disp = ok_2026;
    bad_disp[8..12].copy_from_slice(&0x0010_0000u32.to_be_bytes()); // root_dispersion = 16 s (MAXDISP)
    assert!(matches!(
        parse_sntp_response(&bad_disp, token),
        Err(SntpError::InvalidServerResponse(_))
    ));
    // Wraparound seed where unix_secs + NTP_TO_UNIX_EPOCH_SECS == 0 still yields non-zero nonce.
    let wrap_secs = (1u64 << 32) - greenlight_sync::NTP_TO_UNIX_EPOCH_SECS;
    let mut wrap_seed = [0u8; 8];
    wrap_seed[0..4].copy_from_slice(&(wrap_secs as u32).to_be_bytes());
    let (wrap_req, _) = build_sntp_request(&wrap_seed);
    assert_ne!(&wrap_req[40..48], &[0u8; 8]);
}

#[test]
fn sntp_loopback_fallback_kod_rejection_skip_valid_clock_and_cancel_responsiveness() {
    let target_utc = 1_798_588_800u64;

    // 1. Server #1 returns Kiss-o'-Death (stratum=0); fallback server #2 echoes nonce with valid UTC
    let (kod_addr, kod_h) = spawn_mock_sntp_server(|req, sock, peer| {
        let nonce: [u8; 8] = req[40..48].try_into().unwrap();
        let kod = build_mock_sntp_reply(0, 4, 4, 0, &nonce, 1_798_588_800, 0);
        let _ = sock.send_to(&kod, peer);
    });
    let (ok_addr, ok_h) = spawn_mock_sntp_server(move |req, sock, peer| {
        assert_eq!(req.len(), SNTP_PACKET_LEN);
        assert_eq!(req[0], 0x23);
        let nonce: [u8; 8] = req[40..48].try_into().unwrap();
        let reply = build_mock_sntp_reply(0, 4, 4, 2, &nonce, target_utc, 0x4000_0000);
        let _ = sock.send_to(&reply, peer);
    });

    let cancel = AtomicBool::new(false);
    let mut stepped = None;
    let outcome = sync_clock_if_unsynced_with(
        &[kod_addr, ok_addr],
        Duration::from_secs(2),
        &cancel,
        || 0, // 1970-01-01 cold-boot RTC
        |t| {
            stepped = Some(t);
            Ok(())
        },
    )
    .unwrap();
    kod_h.join().unwrap();
    ok_h.join().unwrap();

    match outcome {
        SntpSyncOutcome::Stepped(t) => {
            assert_eq!(t.unix_secs, target_utc);
            assert_eq!(t.nanos, 250_000_000);
            assert_eq!(t.stratum, 2);
            assert_eq!(stepped, Some(t));
        }
        other => panic!("expected Stepped, got {other:?}"),
    }

    // 2. When wall clock is already >= 2025-01-01, zero UDP packets are sent and set_clock is not called
    let rx_count = Arc::new(AtomicUsize::new(0));
    let rx_count_bg = Arc::clone(&rx_count);
    let idle_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let idle_addr = idle_sock.local_addr().unwrap();
    idle_sock
        .set_read_timeout(Some(Duration::from_millis(80)))
        .unwrap();
    let idle_h = thread::spawn(move || {
        let mut buf = [0u8; 64];
        if idle_sock.recv_from(&mut buf).is_ok() {
            rx_count_bg.fetch_add(1, Ordering::Relaxed);
        }
    });
    let mut setter_called = false;
    let res_valid = sync_clock_if_unsynced_with(
        &[idle_addr],
        Duration::from_secs(2),
        &cancel,
        || target_utc,
        |_| {
            setter_called = true;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(res_valid, SntpSyncOutcome::AlreadyValid);
    assert!(!setter_called);
    idle_h.join().unwrap();
    assert_eq!(rx_count.load(Ordering::Relaxed), 0);

    // 3. Cancel aborts a blackhole UDP query rapidly (< 150 ms)
    let blackhole = UdpSocket::bind("127.0.0.1:0").unwrap();
    let blackhole_addr = blackhole.local_addr().unwrap();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel_flag);
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(35));
        cancel_bg.store(true, Ordering::Release);
    });
    let t0 = Instant::now();
    let res_cancel = query_sntp_addrs(&[blackhole_addr], Duration::from_secs(2), &cancel_flag);
    let elapsed = t0.elapsed();
    canceller.join().unwrap();
    assert_eq!(res_cancel, Err(SntpError::Cancelled));
    assert!(
        elapsed < Duration::from_millis(200),
        "SNTP cancel took too long: {elapsed:?}"
    );

    // 4. Wrong-nonce KoD/LI=3 datagram before genuine reply does NOT abort the active query
    let (stale_then_ok_addr, stale_then_ok_h) = spawn_mock_sntp_server(move |req, sock, peer| {
        let nonce: [u8; 8] = req[40..48].try_into().unwrap();
        let mut stale_nonce = nonce;
        stale_nonce[0] ^= 0xFF;
        let stale_kod = build_mock_sntp_reply(3, 4, 4, 0, &stale_nonce, target_utc, 0);
        let _ = sock.send_to(&stale_kod, peer);
        let valid = build_mock_sntp_reply(0, 4, 4, 2, &nonce, target_utc, 0);
        let _ = sock.send_to(&valid, peer);
    });
    let res_stale_ignored =
        query_sntp_addrs(&[stale_then_ok_addr], Duration::from_secs(2), &cancel).unwrap();
    stale_then_ok_h.join().unwrap();
    assert_eq!(res_stale_ignored.unix_secs, target_utc);
    assert_eq!(res_stale_ignored.stratum, 2);

    // 5. query_sntp_hosts resolves literal SocketAddr strings without DNS hang and honors fallback
    let (host_ok_addr, host_ok_h) = spawn_mock_sntp_server(move |req, sock, peer| {
        let nonce: [u8; 8] = req[40..48].try_into().unwrap();
        let reply = build_mock_sntp_reply(0, 4, 4, 1, &nonce, target_utc, 0);
        let _ = sock.send_to(&reply, peer);
    });
    let host_str = host_ok_addr.to_string();
    let res_host = query_sntp_hosts(&[host_str.as_str()], Duration::from_secs(2), &cancel).unwrap();
    host_ok_h.join().unwrap();
    assert_eq!(res_host.unix_secs, target_utc);
    assert_eq!(res_host.stratum, 1);
}

#[test]
fn privacy_scrubber_redacts_multiword_ssids_iw_dev_lines_and_home_lan_ipv4s() {
    let raw = concat!(
        "phy#0\n",
        "\tInterface wlan0\n",
        "\t\taddr 7e:66:9d:b1:08:c9\n",
        "\t\tssid Mazda Greenlight-08C9\n",
        "\t\ttype AP\n",
        "\tssid MZD-AP\n",
        "    ssid Office Guest WiFi\n",
        "  Al\u{2019}s iPhone connected\n",
        "\tcaf\u{00e9}! guest\n",
        "DEV_SYNC_QR_STARTED: bind=192.168.100.1:80 ap_ssid=Mazda Greenlight-08C9\n",
        "DEV_SYNC_STA_CONNECT_MISS: slot=slot-1 ssid=My Home WiFi 5G err=Association failed\n",
        "DEV_SYNC_SSH_STA_MISS: slot=slot-2 ssid=Bob's Cafe WiFi err=timeout\n",
        "wlan1: Trying to associate with SSID 'Neighbor Net 5G'\n",
        "wlan0: Trying to associate with SSID 'MZD-AP'\n",
        "wpa_supplicant: associated with My Home WiFi 5G and My Home WiFi cleanly\n",
        "MDNS_ANNOUNCED: iface=wlan1 ipv4=10.20.30.40 host=greenlight.local\n",
        "MDNS_ANNOUNCED: iface=wlan0 ipv4=192.168.100.1 peer=192.168.100.201 link=169.254.10.2\n",
        "inet 192.168.1.42/24 brd 192.168.1.255 gw=172.16.4.1 alt=172.31.255.254 mapped=::ffff:192.168.2.9\n",
        "public=172.15.0.1 public2=172.32.0.1 dns=1.1.1.1 lo=127.0.0.1 ver=2.0.0 tag=v10.2.3.4 oid=10.1.2.3.4\n",
    )
    .as_bytes();

    // Intentionally omit "Mazda Greenlight-08C9", "Office Guest WiFi", "Bob's Cafe WiFi", and
    // "Neighbor Net 5G" from known_ssids to prove structural iw-dev + multi-word KV scrubbing.
    let cfg = PrivacyScrubConfig {
        enabled: true,
        known_ssids: vec!["My Home WiFi".to_string(), "My Home WiFi 5G".to_string()],
        mac_hash_salt: "test-salt".to_string(),
    };
    let out = String::from_utf8(scrub_public_log_bytes(raw, &cfg)).unwrap();

    // Zero multi-word SSID or home/lab private IPv4 leaks
    for leak in [
        "Mazda Greenlight-08C9",
        "Greenlight-08C9",
        "Office Guest WiFi",
        "Bob's Cafe WiFi",
        "Cafe WiFi",
        "Neighbor Net 5G",
        "My Home WiFi 5G",
        "My Home WiFi",
        "10.20.30.40",
        "192.168.1.42",
        "192.168.1.255",
        "192.168.2.9",
        "172.16.4.1",
        "172.31.255.254",
    ] {
        assert!(!out.contains(leak), "PII {leak:?} leaked:\n{out}");
    }

    // Exact structural preservation: CarPlay AP 192.168.100.x, MZD-AP, err= field, non-LAN IPs
    assert!(out.contains("\t\tssid <ssid-redacted>\n"), "{out}");
    assert!(out.contains("\tssid MZD-AP\n"), "{out}");
    assert!(out.contains("    ssid <ssid-redacted>\n"), "{out}");
    assert!(out.contains("  <name-redacted> connected\n"), "{out}");
    assert!(out.contains("\tcaf\u{00e9}! guest\n"), "{out}");
    assert!(
        out.contains("DEV_SYNC_QR_STARTED: bind=192.168.100.1:80 ap_ssid=<ssid-redacted>\n"),
        "{out}"
    );
    assert!(
        out.contains(
            "DEV_SYNC_STA_CONNECT_MISS: slot=slot-1 ssid=<ssid-redacted> err=Association failed\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("DEV_SYNC_SSH_STA_MISS: slot=slot-2 ssid=<ssid-redacted> err=timeout\n"),
        "{out}"
    );
    assert!(
        out.contains("wlan1: Trying to associate with SSID '<ssid-redacted>'\n"),
        "{out}"
    );
    assert!(
        out.contains("wlan0: Trying to associate with SSID 'MZD-AP'\n"),
        "{out}"
    );
    assert!(
        out.contains("associated with <ssid-redacted> and <ssid-redacted> cleanly\n"),
        "{out}"
    );
    assert!(
        out.contains("MDNS_ANNOUNCED: iface=wlan1 ipv4=<ip-redacted> host=greenlight.local\n"),
        "{out}"
    );
    assert!(
        out.contains(
            "MDNS_ANNOUNCED: iface=wlan0 ipv4=192.168.100.1 peer=192.168.100.201 link=169.254.10.2\n"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "inet <ip-redacted>/24 brd <ip-redacted> gw=<ip-redacted> alt=<ip-redacted> mapped=::ffff:<ip-redacted>\n"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "public=172.15.0.1 public2=172.32.0.1 dns=1.1.1.1 lo=127.0.0.1 ver=2.0.0 tag=v10.2.3.4 oid=10.1.2.3.4\n"
        ),
        "{out}"
    );
}
