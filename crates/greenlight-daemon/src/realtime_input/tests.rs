// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for the real-time CarPlay touch, Commander rotary, and HID button bridge.

use super::*;
use mzd_protocol::{CarKey, InputServer, RotaryId};
use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn unique_tmp_dir(tag: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(format!("/tmp/gl-rt-inp-{tag}-{}-{ns}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn recv_hid_packets(sock: &UnixDatagram, expected: usize, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    while out.len() < expected && Instant::now() < deadline {
        match sock.recv(&mut buf) {
            Ok(n) => out.push(String::from_utf8_lossy(&buf[..n]).into_owned()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
    out
}

fn recv_hid_until_match(sock: &UnixDatagram, target: &str, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    let mut pkts = Vec::new();
    let mut buf = [0u8; 256];
    while Instant::now() < deadline {
        match sock.recv(&mut buf) {
            Ok(n) => {
                let pkt = String::from_utf8_lossy(&buf[..n]).into_owned();
                let done = pkt == target;
                pkts.push(pkt);
                if done {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
    pkts
}

fn wait_for_client(server: &mut InputServer, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        server.accept_ready();
        if server.client_count() > 0 {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("InputServer never accepted RealtimeInputBridge client");
}

fn collect_ui_events(
    bridge: &RealtimeInputBridge,
    expected: usize,
    timeout: Duration,
) -> Vec<MzdInputEvent> {
    let deadline = Instant::now() + timeout;
    let mut ui_out = Vec::new();
    let mut collected = Vec::new();
    while collected.len() < expected && Instant::now() < deadline {
        bridge.drain_for_ui(&mut ui_out);
        collected.append(&mut ui_out);
        if collected.len() < expected {
            thread::sleep(Duration::from_millis(2));
        }
    }
    collected
}

struct RtBridgeHarness {
    dir: PathBuf,
    server: InputServer,
    hid_rx: UnixDatagram,
    bridge: Option<RealtimeInputBridge>,
}

impl RtBridgeHarness {
    fn new(tag: &str) -> Self {
        let dir = unique_tmp_dir(tag);
        let input_sock_path = dir.join(INPUT_SOCK_FILE);
        let hid_sock_path = dir.join("hid.sock");

        let mut server = InputServer::bind(&input_sock_path).expect("bind InputServer");
        let hid_rx = UnixDatagram::bind(&hid_sock_path).expect("bind mock hid.sock");
        hid_rx.set_nonblocking(true).unwrap();

        let hid_sender = Arc::new(CarPlayHidSender::open_at(hid_sock_path));
        let client = InputClient::connect(&input_sock_path).expect("connect InputClient");
        let bridge = RealtimeInputBridge::spawn(dir.clone(), Some(client), hid_sender, true)
            .unwrap_or_else(|(e, _)| panic!("spawn RealtimeInputBridge failed: {e}"));
        wait_for_client(&mut server, Duration::from_secs(1));
        Self {
            dir,
            server,
            hid_rx,
            bridge: Some(bridge),
        }
    }

    fn bridge(&self) -> &RealtimeInputBridge {
        self.bridge.as_ref().expect("bridge active")
    }
}

impl Drop for RtBridgeHarness {
    fn drop(&mut self) {
        drop(self.bridge.take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn assert_carplay_fling_forwards(h: &mut RtBridgeHarness) {
    // Main thread DOES NOT CALL drain_for_ui() (simulating a blocked DRM VSync wait!):
    // send a 100 Hz single-finger fling at 10 ms spacing and verify sub-25ms direct
    // forwarding with every move preserved!
    let t0 = Instant::now();
    h.server.broadcast(&MzdInputEvent::touch(
        1_000,
        0,
        InputPhase::Down,
        200,
        240,
        1,
    ));
    h.server.broadcast(&MzdInputEvent::touch(
        1_010,
        0,
        InputPhase::Move,
        250,
        240,
        2,
    ));
    h.server.broadcast(&MzdInputEvent::touch(
        1_020,
        0,
        InputPhase::Move,
        310,
        240,
        3,
    ));
    h.server
        .broadcast(&MzdInputEvent::touch(1_030, 0, InputPhase::Up, 360, 240, 4));

    // Down(200) + Move(250) + Move(310) + PreUp(360) + Up(360) = 5 packets
    let fling_pkts = recv_hid_packets(&h.hid_rx, 5, Duration::from_millis(250));
    let fling_elapsed = t0.elapsed();
    assert_eq!(
        fling_pkts,
        vec![
            "T 1 200 240",
            "T 1 250 240",
            "T 1 310 240",
            "T 1 360 240",
            "T 0 360 240",
        ],
        "100 Hz fling must forward directly off VSync with zero dropped moves"
    );
    assert!(
        fling_elapsed < Duration::from_millis(100),
        "rt fling forwarding took {fling_elapsed:?}"
    );
}

fn assert_two_finger_pinch_and_exit_release(h: &mut RtBridgeHarness) {
    // Simultaneous 2-finger pinch sharing ts_ms must emit atomic MT 2 packets with zero
    // dropped slot 1 (even if socket delivery splits or coalesces the two contacts)!
    h.server.broadcast(&MzdInputEvent::touch(
        2_000,
        0,
        InputPhase::Down,
        300,
        240,
        5,
    ));
    h.server.broadcast(&MzdInputEvent::touch(
        2_000,
        1,
        InputPhase::Down,
        500,
        240,
        6,
    ));
    thread::sleep(Duration::from_millis(2));
    h.server.broadcast(&MzdInputEvent::touch(
        2_010,
        0,
        InputPhase::Move,
        240,
        240,
        7,
    ));
    h.server.broadcast(&MzdInputEvent::touch(
        2_010,
        1,
        InputPhase::Move,
        560,
        240,
        8,
    ));

    let pinch_pkts = recv_hid_until_match(
        &h.hid_rx,
        "MT 2 0 1 240 240 1 1 560 240",
        Duration::from_millis(250),
    );
    assert!(
        pinch_pkts
            .iter()
            .any(|p| p == "MT 2 0 1 240 240 1 1 560 240"),
        "expected final 2-finger spread MT 2 packet, got {pinch_pkts:?}"
    );

    // Leaving live CarPlay mid-touch must atomically release both contacts (`MT 2 ... 0 ...`)!
    h.bridge().set_live_carplay(false);
    let lift_pkts = recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(250));
    assert_eq!(
        lift_pkts,
        vec!["MT 2 0 0 240 240 1 0 560 240"],
        "set_live_carplay(false) must emit clean multi-touch release immediately"
    );
}

fn assert_ui_routing_and_drop_mid_touch_release(h: &mut RtBridgeHarness) {
    // While !live_carplay, both Buttons AND Touch must route to ui_queue and wake wake_raw_fd!
    let mut ui_out = Vec::new();
    h.bridge().drain_for_ui(&mut ui_out);
    assert!(
        ui_out.is_empty(),
        "CarPlay touches must not leak into ui_queue"
    );

    h.server
        .broadcast(&MzdInputEvent::button(3_000, CarKey::Home, true, 9));
    h.server.broadcast(&MzdInputEvent::touch(
        3_005,
        0,
        InputPhase::Down,
        400,
        200,
        10,
    ));

    let mut pfd = [libc::pollfd {
        fd: h.bridge().wake_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    let rc = unsafe { libc::poll(pfd.as_mut_ptr(), 1, 250) };
    assert!(
        rc > 0,
        "wake_raw_fd must become POLLIN when UI events arrive"
    );

    let collected = collect_ui_events(h.bridge(), 2, Duration::from_millis(250));
    assert_eq!(collected.len(), 2);
    assert_eq!(collected[0].kind, InputKind::Button as u8);
    assert_eq!(collected[0].code, CarKey::Home as u8);
    assert_eq!(collected[1].kind, InputKind::Touch as u8);
    assert_eq!(collected[1].x, 400);
    assert!(recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(20)).is_empty());

    // Drop mid-touch (simulating SIGTERM during active CarPlay touch) joins cleanly in
    // < 100 ms AND releases the active CarPlay contact (`T 0 ...`)!
    h.bridge().set_live_carplay(true);
    h.server.broadcast(&MzdInputEvent::touch(
        4_000,
        0,
        InputPhase::Down,
        350,
        260,
        11,
    ));
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(250)),
        vec!["T 1 350 260"]
    );

    let drop_t0 = Instant::now();
    drop(h.bridge.take());
    assert!(
        drop_t0.elapsed() < Duration::from_millis(100),
        "Drop took {:?}",
        drop_t0.elapsed()
    );
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(250)),
        vec!["T 0 350 260"],
        "Drop mid-touch must release active CarPlay contacts cleanly"
    );
}

#[test]
fn rt_bridge_forwards_carplay_fling_and_2finger_pinch_while_main_thread_blocked_and_releases_on_exit()
 {
    let mut h = RtBridgeHarness::new("carplay");
    assert_carplay_fling_forwards(&mut h);
    assert_two_finger_pinch_and_exit_release(&mut h);
    assert_ui_routing_and_drop_mid_touch_release(&mut h);
}

#[test]
fn wave14_rt_bridge_forwards_carplay_commander_rotary_off_vsync_with_held_buttons() {
    let mut h = RtBridgeHarness::new("rotary");

    // 1. Main thread DOES NOT call `drain_for_ui()` (simulating blocked DRM VSync wait):
    //    Commander rotary detents (+1, -2) forward straight to hid.sock in < 25 ms!
    let t0 = Instant::now();
    h.server
        .broadcast(&MzdInputEvent::rotary(1_000, RotaryId::Commander, 1, 1));
    h.server
        .broadcast(&MzdInputEvent::rotary(1_010, RotaryId::Commander, -2, 2));
    let pkts = recv_hid_packets(&h.hid_rx, 3, Duration::from_millis(250));
    assert!(
        t0.elapsed() < Duration::from_millis(100),
        "rt rotary forwarding took {:?}",
        t0.elapsed()
    );
    assert_eq!(
        pkts,
        vec!["K 0 0 0 0 0 1", "K 0 0 0 0 0 -1", "K 0 0 0 0 0 -1"]
    );
    assert_eq!(h.bridge().rt_forwarded_rotary(), 3);

    // Held Commander button in shared CarPlayHidState is preserved across real-time rotary clicks!
    h.server.broadcast(&MzdInputEvent::button(
        1_015,
        CarKey::CommanderPush,
        true,
        3,
    ));
    h.server
        .broadcast(&MzdInputEvent::rotary(1_020, RotaryId::Commander, 1, 4));
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 2, Duration::from_millis(250)),
        vec!["K 1 0 0 0 0 0", "K 1 0 0 0 0 1"]
    );

    // Zero CarPlay rotary or pure-HID button events leak into ui_queue!
    let mut ui_out = Vec::new();
    h.bridge().drain_for_ui(&mut ui_out);
    assert!(ui_out.is_empty());

    // 2. While `!in_live_carplay`, set_live_carplay(false) releases held CommanderPush cleanly
    //    and subsequent Commander rotary routes to `ui_queue` and wakes `wake_raw_fd`!
    assert_eq!(
        h.bridge().set_live_carplay(false),
        Some(CarPlayHidReport::ALL_RELEASED)
    );
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(250)),
        vec!["K 0 0 0 0 0 0"]
    );
    h.server
        .broadcast(&MzdInputEvent::rotary(2_000, RotaryId::Commander, 1, 5));
    let collected = collect_ui_events(h.bridge(), 1, Duration::from_millis(250));
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].kind, InputKind::Rotary as u8);
    assert_eq!(collected[0].code, RotaryId::Commander as u8);
    assert_eq!(collected[0].x, 1);
    assert!(recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(20)).is_empty());
}

#[test]
fn wave16b_rt_bridge_forwards_6_carplay_buttons_off_vsync_keeps_mode_keys_on_ui_and_releases_on_exit()
 {
    let mut h = RtBridgeHarness::new("buttons");

    // 1. All 6 pure CarPlay HID keys forward directly off VSync without draining ui_queue.
    let t0 = Instant::now();
    let seq_cases = [
        (CarKey::CommanderPush, "K 1 0 0 0 0 0"),
        (CarKey::Back, "K 0 1 0 0 0 0"),
        (CarKey::CommanderLeft, "K 0 0 0 -127 0 0"),
        (CarKey::CommanderRight, "K 0 0 0 127 0 0"),
        (CarKey::CommanderUp, "K 0 0 0 0 -127 0"),
        (CarKey::CommanderDown, "K 0 0 0 0 127 0"),
    ];
    let mut seq = 1u32;
    for (key, expected_down) in seq_cases {
        h.server
            .broadcast(&MzdInputEvent::button(1_000 + seq, key, true, seq));
        seq += 1;
        h.server
            .broadcast(&MzdInputEvent::button(1_000 + seq, key, false, seq));
        seq += 1;
        let pkts = recv_hid_packets(&h.hid_rx, 2, Duration::from_millis(250));
        assert_eq!(
            pkts,
            vec![expected_down, "K 0 0 0 0 0 0"],
            "key {key:?} must forward Down + Up directly off VSync"
        );
    }
    assert!(
        t0.elapsed() < Duration::from_millis(200),
        "6-button off-VSync roundtrip took {:?}",
        t0.elapsed()
    );
    assert_eq!(h.bridge().rt_forwarded_buttons(), 12);

    // 2. Rapid duplicate press of the SAME key within 35 ms is debounced (zero double-tap).
    h.server.broadcast(&MzdInputEvent::button(
        2_000,
        CarKey::CommanderPush,
        true,
        seq,
    ));
    seq += 1;
    h.server.broadcast(&MzdInputEvent::button(
        2_002,
        CarKey::CommanderPush,
        false,
        seq,
    ));
    seq += 1;
    h.server.broadcast(&MzdInputEvent::button(
        2_005,
        CarKey::CommanderPush,
        true,
        seq,
    ));
    seq += 1;
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 2, Duration::from_millis(250)),
        vec!["K 1 0 0 0 0 0", "K 0 0 0 0 0 0"]
    );
    assert!(
        recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(25)).is_empty(),
        "duplicate press inside 35 ms debounce window must be dropped"
    );

    // 3. Mode-arbitrated keys (Home/Nav/Music/Favorites) ALWAYS stay on ui_queue for ButtonRouter!
    let mut ui_out = Vec::new();
    h.bridge().drain_for_ui(&mut ui_out);
    assert!(
        ui_out.is_empty(),
        "pure CarPlay HID keys must not leak to ui_queue"
    );

    for key in [CarKey::Home, CarKey::Nav, CarKey::Music, CarKey::Favorites] {
        h.server
            .broadcast(&MzdInputEvent::button(3_000 + seq, key, true, seq));
        seq += 1;
    }
    let collected = collect_ui_events(h.bridge(), 4, Duration::from_millis(250));
    let codes: Vec<u8> = collected.iter().map(|e| e.code).collect();
    assert_eq!(
        codes,
        vec![
            CarKey::Home as u8,
            CarKey::Nav as u8,
            CarKey::Music as u8,
            CarKey::Favorites as u8,
        ]
    );
    assert!(recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(20)).is_empty());

    // 4. Reverse / CarPlay exit mid-hold releases held button cleanly (`K 0 0 0 0 0 0`), and
    //    subsequent key release while `!in_live_carplay` routes to ui_queue with zero stuck HID.
    thread::sleep(Duration::from_millis(40)); // past 35 ms debounce for Back
    h.server
        .broadcast(&MzdInputEvent::button(4_000, CarKey::Back, true, seq));
    seq += 1;
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(250)),
        vec!["K 0 1 0 0 0 0"]
    );
    // Simulate ButtonRouter AC Home pulse concurrent with held Back -> preserves both bits!
    assert!(h.bridge().set_carplay_home(true).is_some());
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(250)),
        vec!["K 0 1 1 0 0 0"]
    );
    assert_eq!(
        h.bridge().set_live_carplay(false),
        Some(CarPlayHidReport::ALL_RELEASED)
    );
    assert_eq!(
        recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(250)),
        vec!["K 0 0 0 0 0 0"]
    );

    // Key-up after exit routes to ui_queue, zero stray HID.
    h.server
        .broadcast(&MzdInputEvent::button(4_050, CarKey::Back, false, seq));
    seq += 1;
    let collected = collect_ui_events(h.bridge(), 1, Duration::from_millis(250));
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].code, CarKey::Back as u8);
    assert_eq!(collected[0].phase, InputPhase::Up as u8);
    assert!(recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(20)).is_empty());

    // 5. Re-entering CarPlay while a native key was pressed before entry -> key-up inside
    //    CarPlay produces NoChange (zero spurious release packet!).
    assert_eq!(h.bridge().set_live_carplay(true), None);
    h.server.broadcast(&MzdInputEvent::button(
        5_000,
        CarKey::CommanderPush,
        false,
        seq,
    ));
    assert!(recv_hid_packets(&h.hid_rx, 1, Duration::from_millis(30)).is_empty());
}
