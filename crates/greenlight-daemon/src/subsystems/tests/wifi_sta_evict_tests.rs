// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic unit tests for event-driven `SessionState.peer_ip` tracking and
//! `HalCommand::EvictWifiSta (0x0158)` dispatch.

use crate::subsystems::{
    ConnectCarPlayRequest, EVICT_ALL_NON_SERVICE_IPV4, ForgetCarPlayScope, GuestSubsystems,
    parse_ap_client_ipv4,
};
use greenlight_carplay::{ButtonRouterConfig, ContinuityEvent};
use greenlight_kodo::state::KodoEngine;
use mzd_protocol::HalCommand;
use std::net::Ipv4Addr;

fn evict_cmds(subsys: &mut GuestSubsystems) -> Vec<[u8; 4]> {
    subsys
        .outbox_hal
        .drain(..)
        .filter_map(|cmd| match cmd {
            HalCommand::EvictWifiSta { ipv4 } => Some(ipv4),
            _ => None,
        })
        .collect()
}

fn live_subsys() -> (KodoEngine, GuestSubsystems) {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected(0, &mut eng, 0.0);
    subsys.set_power_awake(true);
    subsys.outbox_hal.clear();
    subsys.outbox_continuity.clear();
    (eng, subsys)
}

struct SessionEvt<'a> {
    connected: bool,
    name: Option<&'a str>,
    wireless: bool,
    peer_ip: Option<&'a str>,
    bt_mac: Option<&'a str>,
    session_id: u64,
    ts_ms: u64,
}

fn send_session(subsys: &mut GuestSubsystems, eng: &mut KodoEngine, ev: SessionEvt<'_>) {
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: ev.connected,
            device_name: ev.name.map(str::to_string),
            wireless: ev.wireless,
            peer_ip: ev.peer_ip.map(str::to_string),
            bt_mac: ev.bt_mac.map(str::to_string),
            session_id: ev.session_id,
        },
        ev.ts_ms,
        eng,
        ev.ts_ms as f64 / 1000.0,
    );
}

fn next_session_id(subsys: &GuestSubsystems) -> u64 {
    subsys.latest_seen_session_id().unwrap_or(0) + 1
}

fn current_session_id(subsys: &GuestSubsystems) -> u64 {
    subsys
        .active_session_id()
        .or_else(|| subsys.tearing_down_session_id())
        .or_else(|| subsys.latest_seen_session_id())
        .unwrap_or(1)
}

fn connect_wireless(
    subsys: &mut GuestSubsystems,
    eng: &mut KodoEngine,
    name: &str,
    peer_ip: &str,
    bt_mac: Option<&str>,
    ts_ms: u64,
) {
    let session_id = next_session_id(subsys);
    send_session(
        subsys,
        eng,
        SessionEvt {
            connected: true,
            name: Some(name),
            wireless: true,
            peer_ip: Some(peer_ip),
            bt_mac,
            session_id,
            ts_ms,
        },
    );
}

fn refresh_wireless(
    subsys: &mut GuestSubsystems,
    eng: &mut KodoEngine,
    name: &str,
    peer_ip: &str,
    bt_mac: Option<&str>,
    ts_ms: u64,
) {
    let session_id = current_session_id(subsys);
    send_session(
        subsys,
        eng,
        SessionEvt {
            connected: true,
            name: Some(name),
            wireless: true,
            peer_ip: Some(peer_ip),
            bt_mac,
            session_id,
            ts_ms,
        },
    );
}

fn disconnect_session(
    subsys: &mut GuestSubsystems,
    eng: &mut KodoEngine,
    wireless: bool,
    ts_ms: u64,
) {
    let session_id = current_session_id(subsys);
    send_session(
        subsys,
        eng,
        SessionEvt {
            connected: false,
            name: None,
            wireless,
            peer_ip: None,
            bt_mac: None,
            session_id,
            ts_ms,
        },
    );
}

#[test]
fn parse_ap_client_ipv4_validates_softap_pool_and_rejects_out_of_range() {
    assert_eq!(
        parse_ap_client_ipv4("192.168.100.100"),
        Some(Ipv4Addr::new(192, 168, 100, 100))
    );
    assert_eq!(
        parse_ap_client_ipv4(" 192.168.100.200 "),
        Some(Ipv4Addr::new(192, 168, 100, 200))
    );
    assert_eq!(
        parse_ap_client_ipv4("::ffff:192.168.100.142"),
        Some(Ipv4Addr::new(192, 168, 100, 142))
    );
    for bad in [
        "",
        "0.0.0.0",
        "192.168.100.1",
        "192.168.100.99",
        "192.168.100.201",
        "192.168.100.255",
        "127.0.0.1",
        "198.51.100.105",
        "fe80::1",
        "not-an-ip",
    ] {
        assert_eq!(parse_ap_client_ipv4(bad), None, "must reject '{bad}'");
    }
}

#[test]
fn wifi_sta_evict_arms_on_disconnect_switch_and_forget_flushes_on_session_end() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";
    let mac_b = "02:00:00:00:00:BB";

    // 1. Phone A connects (peer_ip first, bt_mac enriched on SessionState #2).
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        None,
        1_000,
    );
    assert_eq!(
        subsys.active_wireless_peer_ip(),
        Some(Ipv4Addr::new(192, 168, 100, 105))
    );
    assert_eq!(subsys.known_peer_ip_for_mac(mac_a), None);

    refresh_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        1_200,
    );
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_a),
        Some(Ipv4Addr::new(192, 168, 100, 105))
    );
    assert!(evict_cmds(&mut subsys).is_empty());

    // 2. Intentional user Disconnect arms eviction (must NOT evict before SessionState(false)
    //    so RTSP TEARDOWN reaches the iPhone first), then flushes on SessionState(false)!
    subsys.on_disconnect_carplay_session(Some(mac_a.into()), false, true, 1_500, &mut eng, 1.5);
    assert!(
        evict_cmds(&mut subsys).is_empty(),
        "must wait for SessionState(false) before evicting active session STA"
    );
    disconnect_session(&mut subsys, &mut eng, true, 1_505);
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);

    // 3. 2-phone switch preempt: Phone A live -> ConnectDevice(Phone B) arms Phone A eviction
    //    and flushes immediately on Phone A's SessionState(false) without touching Phone B!
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        2_000,
    );
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some(mac_b.into()),
            target_device_name: Some("Phone B".into()),
            active_bt_mac_to_preempt: Some(mac_a.into()),
            force_local_teardown: true,
        },
        2_500,
        &mut eng,
        2.5,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 2_505);
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);

    // 4. ForgetDevice(ActiveSession) on Phone B arms eviction, prunes map, flushes on SessionState(false).
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.106",
        Some(mac_b),
        3_000,
    );
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_b),
        Some(Ipv4Addr::new(192, 168, 100, 106))
    );
    subsys.on_forget_carplay_device(
        Some(mac_b.into()),
        None,
        ForgetCarPlayScope::ActiveSession,
        3_500,
        &mut eng,
        3.5,
    );
    assert_eq!(subsys.known_peer_ip_for_mac(mac_b), None);
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 3_505);
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 106]]);
}

#[test]
fn wifi_sta_evict_immediate_on_idle_forget_and_clear_pairings_clear_all() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";
    let mac_b = "02:00:00:00:00:BB";

    // Learn Phone A = .105 and Phone B = .106, leaving Phone B live.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        1_000,
    );
    disconnect_session(&mut subsys, &mut eng, true, 1_100);
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.106",
        Some(mac_b),
        1_200,
    );
    assert!(evict_cmds(&mut subsys).is_empty());

    // 1. Forgetting unrelated idle Phone A evicts .105 IMMEDIATELY while keeping Phone B live.
    subsys.on_forget_carplay_device(
        Some(mac_a.into()),
        None,
        ForgetCarPlayScope::Unrelated,
        1_500,
        &mut eng,
        1.5,
    );
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);
    assert_eq!(subsys.known_peer_ip_for_mac(mac_a), None);
    assert!(subsys.modes.carplay_connected());
    assert_eq!(
        subsys.active_wireless_peer_ip(),
        Some(Ipv4Addr::new(192, 168, 100, 106))
    );

    // 2. ClearPairings while Phone B is live clears map, arms [0,0,0,0], flushes on SessionState(false).
    subsys.on_clear_carplay_pairings(true, 2_000, &mut eng, 2.0);
    assert_eq!(subsys.known_peer_ip_for_mac(mac_b), None);
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 2_005);
    assert_eq!(evict_cmds(&mut subsys), vec![EVICT_ALL_NON_SERVICE_IPV4]);

    // 3. ClearPairings while idle emits [0,0,0,0] immediately.
    subsys.on_clear_carplay_pairings(false, 2_500, &mut eng, 2.5);
    assert_eq!(evict_cmds(&mut subsys), vec![EVICT_ALL_NON_SERVICE_IPV4]);
}

#[test]
fn wifi_sta_evict_never_fires_on_involuntary_drop_unsupported_non_wireless_or_shutdown_quiesce() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";

    // 1. Involuntary RF drop emits ZERO EvictWifiSta.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        1_000,
    );
    disconnect_session(&mut subsys, &mut eng, true, 1_500);
    assert!(evict_cmds(&mut subsys).is_empty());

    // 2. ShutdownRequested quiesce disconnect emits ZERO EvictWifiSta.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        2_000,
    );
    subsys.set_power_awake(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    disconnect_session(&mut subsys, &mut eng, true, 2_010);
    assert!(evict_cmds(&mut subsys).is_empty());

    // 3. Unexpected non-wireless connected SessionState fails loud and never attaches or records
    //    a wlan0 peer IP.
    subsys.set_power_awake(true);
    let non_wireless_sid = next_session_id(&subsys);
    send_session(
        &mut subsys,
        &mut eng,
        SessionEvt {
            connected: true,
            name: Some("Unsupported Wired iPhone"),
            wireless: false,
            peer_ip: Some("192.168.100.109"),
            bt_mac: None,
            session_id: non_wireless_sid,
            ts_ms: 3_000,
        },
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.active_wireless_peer_ip(), None);
    assert!(evict_cmds(&mut subsys).is_empty());

    // 4. ShutdownRequested quiesce cancels any armed pending eviction so zero EvictWifiSta fires
    //    during the 250 ms shutdown window.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        4_000,
    );
    subsys.on_disconnect_carplay_session(Some(mac_a.into()), false, false, 4_100, &mut eng, 4.1);
    subsys.set_power_awake(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    disconnect_session(&mut subsys, &mut eng, true, 4_105);
    assert!(evict_cmds(&mut subsys).is_empty());
}

#[test]
fn wifi_sta_evict_recycled_dhcp_ip_and_dying_session_refresh_isolation() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";
    let mac_b = "02:00:00:00:00:BB";

    // 1. Phone A held .105, then DHCP recycled .105 to Phone B: Phone A's stale entry MUST be
    //    pruned so forgetting Phone A never evicts Phone B!
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        1_000,
    );
    disconnect_session(&mut subsys, &mut eng, true, 1_100);
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.105",
        Some(mac_b),
        1_200,
    );
    assert_eq!(subsys.known_peer_ip_for_mac(mac_a), None);
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_b),
        Some(Ipv4Addr::new(192, 168, 100, 105))
    );
    subsys.on_forget_carplay_device(
        Some(mac_a.into()),
        None,
        ForgetCarPlayScope::Unrelated,
        1_300,
        &mut eng,
        1.3,
    );
    assert!(evict_cmds(&mut subsys).is_empty());

    // 2. Async user disconnect (force_local_teardown=false) + in-flight SameSessionRefresh BEFORE
    //    SessionState(false) MUST keep armed eviction intact and flush on SessionState(false)!
    subsys.on_disconnect_carplay_session(Some(mac_b.into()), false, false, 2_000, &mut eng, 2.0);
    assert!(evict_cmds(&mut subsys).is_empty());
    refresh_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.105",
        Some(mac_b),
        2_002,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 2_010);
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);

    // 3. Disconnect-free 2-phone switch: Phone A (.105) preempted by Phone B (.106) without an
    //    intervening SessionState(false) flushes Phone A's .105 eviction immediately!
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        3_000,
    );
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some(mac_b.into()),
            target_device_name: Some("Phone B".into()),
            active_bt_mac_to_preempt: Some(mac_a.into()),
            force_local_teardown: true,
        },
        3_500,
        &mut eng,
        3.5,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.106",
        Some(mac_b),
        3_550,
    );
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);
}

#[test]
fn wifi_sta_evict_survives_inflight_refresh_after_force_local_teardown() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";
    let mac_b = "02:00:00:00:00:BB";

    // 1. Disconnect with force_local_teardown=true + queued SessionState(true) identity refresh
    //    MUST keep eviction armed and flush on SessionState(false).
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        None,
        1_000,
    );
    subsys.on_disconnect_carplay_session(Some(mac_a.into()), false, true, 1_050, &mut eng, 1.05);
    assert!(evict_cmds(&mut subsys).is_empty());
    refresh_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        1_060,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 1_080);
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);

    // 2. Forget(ActiveSession) + queued SessionState(true) refresh MUST keep eviction armed AND
    //    must never resurrect the forgotten MAC->IP entry in bt_mac_to_ip.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        None,
        2_000,
    );
    subsys.on_forget_carplay_device(
        Some(mac_a.into()),
        None,
        ForgetCarPlayScope::ActiveSession,
        2_050,
        &mut eng,
        2.05,
    );
    assert_eq!(subsys.known_peer_ip_for_mac(mac_a), None);
    assert!(evict_cmds(&mut subsys).is_empty());
    refresh_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        2_060,
    );
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_a),
        None,
        "in-flight refresh must not resurrect forgotten MAC->IP mapping"
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 2_080);
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);

    // 3. ClearPairings while live + queued SessionState(true) refresh MUST keep [0,0,0,0] armed
    //    AND must not resurrect cleared MAC->IP entries.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        None,
        3_000,
    );
    subsys.on_clear_carplay_pairings(true, 3_050, &mut eng, 3.05);
    assert!(evict_cmds(&mut subsys).is_empty());
    refresh_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        3_060,
    );
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_a),
        None,
        "in-flight refresh must not resurrect cleared MAC->IP mapping"
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 3_080);
    assert_eq!(evict_cmds(&mut subsys), vec![EVICT_ALL_NON_SERVICE_IPV4]);

    // 4. Duplicate-name 2-phone switch (both named "iPhone", bt_mac=None) + queued
    //    SessionState(true, .105) after force_local_teardown MUST keep .105 armed.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "iPhone",
        "192.168.100.105",
        None,
        4_000,
    );
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some(mac_b.into()),
            target_device_name: Some("iPhone".into()),
            active_bt_mac_to_preempt: Some(mac_a.into()),
            force_local_teardown: true,
        },
        4_050,
        &mut eng,
        4.05,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    refresh_wireless(
        &mut subsys,
        &mut eng,
        "iPhone",
        "192.168.100.105",
        None,
        4_060,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    disconnect_session(&mut subsys, &mut eng, true, 4_080);
    assert_eq!(evict_cmds(&mut subsys), vec![[192, 168, 100, 105]]);
}

#[test]
fn wifi_sta_evict_cancels_on_rapid_reconnect_without_bt_mac_and_preserves_clear_all() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";
    let mac_b = "02:00:00:00:00:BB";

    // 1. Rapid A -> B -> A switch when Phone A connected with bt_mac: None:
    //    armed TargetIp(.105) retains mac_a from preempt_bt_mac so tapping Connect(A) cancels it.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        None,
        1_000,
    );
    assert_eq!(subsys.known_peer_ip_for_mac(mac_a), None);
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some(mac_b.into()),
            target_device_name: Some("Phone B".into()),
            active_bt_mac_to_preempt: Some(mac_a.into()),
            force_local_teardown: true,
        },
        1_050,
        &mut eng,
        1.05,
    );
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some(mac_a.into()),
            target_device_name: Some("Phone A".into()),
            active_bt_mac_to_preempt: None,
            force_local_teardown: false,
        },
        1_070,
        &mut eng,
        1.07,
    );
    disconnect_session(&mut subsys, &mut eng, true, 1_090);
    assert!(evict_cmds(&mut subsys).is_empty());

    // 2. Rapid Disconnect(A) -> Connect(A) when Phone A connected with bt_mac: None also cancels.
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        None,
        2_000,
    );
    subsys.on_disconnect_carplay_session(Some(mac_a.into()), false, true, 2_050, &mut eng, 2.05);
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some(mac_a.into()),
            target_device_name: Some("Phone A".into()),
            active_bt_mac_to_preempt: None,
            force_local_teardown: false,
        },
        2_070,
        &mut eng,
        2.07,
    );
    disconnect_session(&mut subsys, &mut eng, true, 2_090);
    assert!(evict_cmds(&mut subsys).is_empty());

    // 3. Armed ClearAllNonService (0.0.0.0) must NEVER downgrade to a single-IP TargetIp on
    //    pairing-window reject or another single-IP disconnect arm before SessionState(false).
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        3_000,
    );
    subsys.on_clear_carplay_pairings(true, 3_050, &mut eng, 3.05);
    subsys.on_set_pairing_mode(true);
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.106",
        Some(mac_b),
        3_060,
    );
    subsys.on_set_pairing_mode(false);
    // Also simulate an in-flight SessionState(true) followed by a single-IP Disconnect arm.
    refresh_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        3_065,
    );
    subsys.on_disconnect_carplay_session(Some(mac_a.into()), false, true, 3_070, &mut eng, 3.07);
    disconnect_session(&mut subsys, &mut eng, true, 3_080);
    assert_eq!(evict_cmds(&mut subsys), vec![EVICT_ALL_NON_SERVICE_IPV4]);

    // 4. NACK diagnostic label for HalCommand::EvictWifiSta is explicit.
    assert_eq!(
        crate::mzd_adapter::hal_command_label(&HalCommand::EvictWifiSta {
            ipv4: [192, 168, 100, 105],
        }),
        "EvictWifiSta"
    );
}

#[test]
fn wifi_sta_evict_cancels_armed_target_on_strictly_newer_live_session_same_ip() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";

    // Pairing reject (.105, session_id=1) -> CancelPairing -> Phone A reconnects on strictly
    // newer session_id=2 (.105) before SessionState(false, 1) arrives: MUST cancel armed
    // pending_evict so stale SessionState(false, 1) is ignored AND a subsequent involuntary
    // RF drop (SessionState(false, 2)) emits ZERO EvictWifiSta!
    subsys.on_set_pairing_mode(true);
    send_session(
        &mut subsys,
        &mut eng,
        SessionEvt {
            connected: true,
            name: Some("Phone A"),
            wireless: true,
            peer_ip: Some("192.168.100.105"),
            bt_mac: Some(mac_a),
            session_id: 1,
            ts_ms: 1_000,
        },
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    subsys.on_set_pairing_mode(false);
    send_session(
        &mut subsys,
        &mut eng,
        SessionEvt {
            connected: true,
            name: Some("Phone A"),
            wireless: true,
            peer_ip: Some("192.168.100.105"),
            bt_mac: Some(mac_a),
            session_id: 2,
            ts_ms: 1_100,
        },
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_a),
        Some(Ipv4Addr::new(192, 168, 100, 105))
    );
    send_session(
        &mut subsys,
        &mut eng,
        SessionEvt {
            connected: false,
            name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
            ts_ms: 1_150,
        },
    );
    assert!(subsys.modes.carplay_connected());
    send_session(
        &mut subsys,
        &mut eng,
        SessionEvt {
            connected: false,
            name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
            ts_ms: 1_300,
        },
    );
    assert!(
        evict_cmds(&mut subsys).is_empty(),
        "involuntary RF drop of strictly newer live session_id=2 must never detonate stale TargetIp"
    );
}

#[test]
fn wifi_sta_evict_cancels_on_dhcp_ip_recycle_after_forget_and_clear_all() {
    let (mut eng, mut subsys) = live_subsys();
    let mac_a = "02:00:00:00:00:AA";
    let mac_b = "02:00:00:00:00:BB";

    // 1. DHCP IP recycle after ForgetDevice(ActiveSession): Phone A (.105, session_id=1) is
    //    forgotten; Phone B receives recycled DHCP .105 and connects on session_id=2 BEFORE
    //    SessionState(false, 1) arrives -> MUST cancel pending_evict, record mac_b -> .105, and
    //    NEVER evict Phone B on involuntary RF drop!
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        2_000,
    );
    subsys.on_forget_carplay_device(
        Some(mac_a.into()),
        None,
        ForgetCarPlayScope::ActiveSession,
        2_050,
        &mut eng,
        2.05,
    );
    assert_eq!(subsys.known_peer_ip_for_mac(mac_a), None);
    assert!(evict_cmds(&mut subsys).is_empty());

    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.105",
        Some(mac_b),
        2_100,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_b),
        Some(Ipv4Addr::new(192, 168, 100, 105)),
        "new live occupant Phone B must record its recycled DHCP IP"
    );
    assert_eq!(subsys.known_peer_ip_for_mac(mac_a), None);
    // Stale SessionState(false, 1) is ignored; involuntary drop of session_id=2 emits ZERO evict.
    send_session(
        &mut subsys,
        &mut eng,
        SessionEvt {
            connected: false,
            name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
            ts_ms: 2_120,
        },
    );
    disconnect_session(&mut subsys, &mut eng, true, 2_300);
    assert!(evict_cmds(&mut subsys).is_empty());

    // 2. ClearPairings (ClearAllNonService) followed by an accepted strictly newer wireless
    //    session: MUST cancel ClearAllNonService, record mac_b -> .106, and emit ZERO
    //    EvictWifiSta on a later involuntary RF drop!
    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone A",
        "192.168.100.105",
        Some(mac_a),
        3_000,
    );
    subsys.on_clear_carplay_pairings(true, 3_050, &mut eng, 3.05);
    assert!(evict_cmds(&mut subsys).is_empty());

    connect_wireless(
        &mut subsys,
        &mut eng,
        "Phone B",
        "192.168.100.106",
        Some(mac_b),
        3_100,
    );
    assert!(evict_cmds(&mut subsys).is_empty());
    assert_eq!(
        subsys.known_peer_ip_for_mac(mac_b),
        Some(Ipv4Addr::new(192, 168, 100, 106))
    );
    disconnect_session(&mut subsys, &mut eng, true, 3_300);
    assert!(evict_cmds(&mut subsys).is_empty());
}
