// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for Bluetooth pairing synchronization, cached paired-device boot hydration,
//! hot-swap MAC resolution, coex protection, and SSP confirmation across Reverse.

use super::{make_bt_device, make_clock};
use crate::guest_storage::{CachedPairedDevice, GuestSettings, GuestStorage};
use crate::pairing::{
    BtEventSnapshot, BtFaultAction, apply_bt_event_to_kodo, apply_bt_ssp_to_kodo,
};
use crate::subsystems::{
    ActiveCarPlayTransport, ForgetCarPlayScope, GuestSubsystems, PendingTargetState,
};
use crate::supervisor::bt_actions::{
    ActiveCarPlaySessionSnapshot, ForgetContinuityPlan, ForgetDeviceMatchInput,
    is_forgetting_last_bt_device, plan_forget_paired_device,
};
use crate::supervisor::bt_fault::{
    BtFaultKind, classify_bt_fault, format_transient_pairing_notice,
};
use crate::supervisor::bt_pairing::{
    BtBondedOutcome, BtDeviceBondedInput, BtEventInput, BtPairingSync, CachedPrimaryHint,
    PAIRING_ACK_GRACE, bt_devices_to_cached, connected_bt_mac, resolve_active_carplay_bt_mac,
    resolve_live_session_bt_mac, should_preserve_hydrated_bt_cache, should_sync_bt_disk_cache,
};
use crate::supervisor::settings_maint::hydrate_kodo_and_subsys_from_settings;
use crate::supervisor::video::carplay::{
    ActiveMacUpdate, CarPlayVideoState, SessionEdgeSyncInputs, apply_session_edge_to_bt_state,
    maybe_promote_cached_carplay_device,
};
use greenlight_carplay::{ButtonRouterConfig, ContinuityCommand, ContinuityEvent};
use greenlight_kodo::state::{
    CarPlayLinkStatus, ConfirmKind, HardKey, KodoAction, KodoEngine, KodoInput, PairedDeviceUi,
    Screen, StackStr, WarningId,
};
use mzd_protocol::{
    BluetoothDevice, BtPairingEndReason, HalCommand, VehicleWarningsEvent, WARN_OIL_PRESSURE,
    WARN_SRC_0157,
};
use std::time::{Duration, Instant};

struct BtHarness {
    engine: KodoEngine,
    subsys: GuestSubsystems,
    pairing: BtPairingSync,
    t0: Instant,
    next_session_id: u64,
}

impl BtHarness {
    fn new() -> Self {
        Self {
            engine: KodoEngine::new_live(),
            subsys: GuestSubsystems::new(ButtonRouterConfig::default(), None),
            pairing: BtPairingSync::default(),
            t0: Instant::now(),
            next_session_id: 1,
        }
    }

    fn start_pairing(&mut self, offset_ms: u64) {
        self.pairing.on_start_pairing(
            self.t0 + Duration::from_millis(offset_ms),
            &mut self.engine,
            (offset_ms as f64) * 1e-3,
        );
    }

    fn cancel_pairing(&mut self, expired: bool, offset_ms: u64) {
        self.pairing.on_cancel_pairing(
            expired,
            self.t0 + Duration::from_millis(offset_ms),
            &mut self.engine,
            (offset_ms as f64) * 1e-3,
        );
    }

    fn bt_event(
        &mut self,
        discoverable: bool,
        remaining_s: u16,
        devices: &[BluetoothDevice],
        fault: Option<&str>,
        offset_ms: u64,
        now_ms: u64,
    ) {
        // Mirror real Layer-1 `mzdd` wire semantics (`is_ready() == Ready && fault.is_none()`):
        // every `HalEvent::Bluetooth` carrying `fault: Some(...)` arrives with `bt_ready: false`.
        self.bt_event_raw(
            BtEventInput {
                adapter_name: "Mazda Greenlight",
                discoverable,
                remaining_s,
                bt_ready: fault.is_none(),
                carplay_live: self.subsys.modes.carplay_connected(),
                devices,
                fault,
            },
            offset_ms,
            now_ms,
        );
    }

    fn bt_event_raw(&mut self, input: BtEventInput<'_>, offset_ms: u64, now_ms: u64) {
        self.pairing.on_bt_event(
            input,
            make_clock(
                self.t0 + Duration::from_millis(offset_ms),
                now_ms,
                (now_ms as f64) * 1e-3,
            ),
            &mut self.subsys,
            &mut self.engine,
        );
    }

    fn device_bonded(
        &mut self,
        mac: &str,
        name: &str,
        connected: bool,
        offset_ms: u64,
        now_ms: u64,
    ) -> BtBondedOutcome {
        self.pairing.on_device_bonded(
            BtDeviceBondedInput {
                mac,
                name,
                connected,
            },
            make_clock(
                self.t0 + Duration::from_millis(offset_ms),
                now_ms,
                (now_ms as f64) * 1e-3,
            ),
            &mut self.subsys,
            &mut self.engine,
        )
    }

    fn pairing_ended(&mut self, reason: BtPairingEndReason, offset_ms: u64) {
        self.pairing.on_pairing_ended(
            reason,
            self.t0 + Duration::from_millis(offset_ms),
            &mut self.subsys,
            &mut self.engine,
        );
    }

    fn connect_session(&mut self, name: &str, now_ms: u64) {
        let session_id = self.next_session_id;
        self.next_session_id += 1;
        self.subsys.on_continuity_event(
            ContinuityEvent::SessionState {
                connected: true,
                device_name: Some(name.into()),
                wireless: true,
                peer_ip: None,
                bt_mac: None,
                session_id,
            },
            now_ms,
            &mut self.engine,
            (now_ms as f64) * 1e-3,
        );
    }

    fn radio_priority(&mut self, wifi_priority: bool, now_ms: u64) {
        self.subsys.on_continuity_event(
            ContinuityEvent::RadioPriority { wifi_priority },
            now_ms,
            &mut self.engine,
            (now_ms as f64) * 1e-3,
        );
    }
}

#[test]
fn connected_bt_mac_returns_first_connected_device() {
    let devices = vec![
        make_bt_device("11:22:33:44:55:66", "Passenger iPhone", false, false),
        make_bt_device("aa:bb:cc:dd:ee:01", "Bench iPhone", true, false),
    ];
    assert_eq!(connected_bt_mac(&devices), Some("aa:bb:cc:dd:ee:01".into()));
    assert_eq!(connected_bt_mac(&devices[..1]), None);
}

fn open_pairing_from_device_horizon(h: &mut BtHarness, phone_a_addr: &str) {
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), 1.0);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), 1.1);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Right), 1.15);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Right), 1.2);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.3);
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    assert!(h.engine.frame().pairing.session.is_active());
    let _ = h.engine.drain_actions().count();

    h.start_pairing(0);
    h.subsys.on_set_pairing_mode(true);
    h.subsys.on_disconnect_carplay_session(
        Some(phone_a_addr.into()),
        false,
        true,
        1_300,
        &mut h.engine,
        1.3,
    );
    h.subsys.push_hal(HalCommand::BtStartPairing);
    h.subsys.outbox_hal.clear();
    h.subsys.outbox_continuity.clear();
}

#[test]
fn post_pair_handoff_cancels_bt_flushes_deferred_coex_exits_kodo_and_preserves_pair_coex_1() {
    let mut h = BtHarness::new();
    let phone_a = make_bt_device("AA:BB:CC:DD:EE:01", "Driver iPhone", true, false);
    let phone_prev = make_bt_device("AA:BB:CC:DD:EE:02", "Work iPhone", false, false);
    let phone_b = make_bt_device("11:22:33:44:55:66", "Passenger iPhone", false, true);
    let initial_phones = vec![phone_a.clone(), phone_prev.clone()];

    apply_bt_event_to_kodo(
        &mut h.engine,
        &BtEventSnapshot {
            adapter_name: "Mazda Greenlight",
            discoverable: false,
            remaining_s: 0,
            expired: false,
            devices: &initial_phones,
            fault_action: BtFaultAction::default(),
        },
        0.5,
    );
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), 0.45);
    h.connect_session("Driver iPhone", 500);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);

    open_pairing_from_device_horizon(&mut h, &phone_a.address);

    h.bt_event(true, 118, &initial_phones, None, 200, 1_500);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());

    h.connect_session("Driver iPhone", 2_000);
    h.radio_priority(true, 2_010);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.subsys.outbox_hal.is_empty());
    assert!(h.engine.frame().pairing.session.is_active());
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    h.subsys.outbox_continuity.clear();

    // Authoritative Layer-1 `HalEvent::Bluetooth` + `HalEvent::BtDeviceBonded` (`0x0023`).
    let all_phones = vec![phone_a, phone_prev, phone_b.clone()];
    h.bt_event(true, 95, &all_phones, None, 3_050, 3_050);
    let paired_out = h.device_bonded(&phone_b.address, &phone_b.name, false, 3_050, 3_050);
    assert_eq!(
        paired_out.paired_mac.as_deref(),
        Some(phone_b.address.as_str())
    );
    assert_eq!(
        paired_out.paired_name.as_deref(),
        Some(phone_b.name.as_str())
    );
    assert!(!h.subsys.is_bt_pairing_active());
    assert!(h.subsys.is_pairing_handoff_active());
    assert_eq!(
        h.subsys.outbox_hal.drain(..).collect::<Vec<_>>(),
        vec![
            HalCommand::BtCancelPairing,
            HalCommand::SetRadioCoex {
                wifi_priority: false,
            },
        ]
    );
    assert_eq!(
        h.subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::ConnectSession {
            bt_mac: Some(phone_b.address),
        }]
    );
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.horizon.is_pairing_open());
    assert!(!h.engine.frame().pairing.horizon.is_device_horizon_open());
    assert_eq!(h.engine.frame().screen, Screen::Home);

    verify_post_bond_coex_shield_and_handoff(&mut h, &all_phones);
}

fn verify_post_bond_coex_shield_and_handoff(h: &mut BtHarness, all_phones: &[BluetoothDevice]) {
    // Stale `discoverable=true` frame during post-cancel grace must not reopen pairing.
    h.bt_event(true, 94, all_phones, None, 3_100, 3_100);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.horizon.is_pairing_open());

    // Authoritative `BtPairingEnded(Bonded)` must neither mark expired nor disturb active handoff.
    h.bt_event(false, 0, all_phones, None, 3_150, 3_150);
    h.pairing_ended(BtPairingEndReason::Bonded, 3_150);
    assert!(!h.engine.frame().pairing.session.is_expired());
    assert!(h.subsys.is_pairing_handoff_active());

    h.radio_priority(true, 3_270);
    assert!(h.subsys.outbox_hal.is_empty());
    h.connect_session("Passenger iPhone", 3_500);
    assert!(h.subsys.modes.carplay_connected());
    assert!(h.subsys.is_pending_carplay_foreground());
    assert_eq!(h.engine.frame().screen, Screen::Home);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), 3.6);
    assert!(
        h.subsys
            .on_video_stream_live(true, 3_600, &mut h.engine, 3.6)
    );
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(!h.subsys.is_pairing_handoff_active());
    assert!(h.subsys.outbox_hal.iter().any(|c| matches!(
        c,
        HalCommand::SetRadioCoex {
            wifi_priority: true
        }
    )));
}

#[test]
fn bt_pairing_sync_preserves_timeout_expiry_and_never_expires_on_manual_stop() {
    let mut h = BtHarness::new();

    // 1. Manual stop -> `BtPairingEnded(Cancelled)` must NOT mark expired.
    h.start_pairing(0);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(true, 120, &[], None, 100, 100);
    assert!(h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.session.is_expired());

    h.cancel_pairing(false, 500);
    h.subsys.on_set_pairing_mode(false);
    h.bt_event(false, 0, &[], None, 600, 600);
    h.pairing_ended(BtPairingEndReason::Cancelled, 600);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.session.is_expired());

    // 2. Layer-1 authoritative timeout -> `BtPairingEnded(TimedOut)` marks expired & persists.
    h.start_pairing(2_000);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(true, 120, &[], None, 2_100, 2_100);
    h.bt_event(false, 0, &[], None, 122_000, 122_000);
    h.pairing_ended(BtPairingEndReason::TimedOut, 122_000);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(h.engine.frame().pairing.session.is_expired());

    h.bt_event(false, 0, &[], None, 123_000, 123_000);
    assert!(h.engine.frame().pairing.session.is_expired());

    // 3. Kodo local 120 s timer fires `CancelBtPairing { expired: true }` ahead of Layer-1 timer:
    //    subsequent `BtPairingEnded(Cancelled)` + idle `Bluetooth` MUST preserve `expired == true`,
    //    and consume `LocalExpired` so a later external `BtPairingEnded(Cancelled)` clears expired.
    h.start_pairing(130_000);
    h.subsys.on_set_pairing_mode(true);
    h.engine
        .set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    h.cancel_pairing(true, 250_000);
    h.subsys.on_set_pairing_mode(false);
    h.bt_event(false, 0, &[], None, 251_000, 251_000);
    h.pairing_ended(BtPairingEndReason::Cancelled, 251_000);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(h.engine.frame().pairing.session.is_expired());
    h.bt_event(false, 0, &[], None, 252_000, 252_000);
    assert!(h.engine.frame().pairing.session.is_expired());
    // External/CLI pairing session closing with `Cancelled` (no Kodo `on_start_pairing`) must
    // NOT inherit the already-consumed `LocalExpired` flag.
    h.bt_event(true, 60, &[], None, 253_000, 253_000);
    h.bt_event(false, 0, &[], None, 254_000, 254_000);
    h.pairing_ended(BtPairingEndReason::Cancelled, 254_000);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.session.is_expired());

    // 4. Authoritative `BtPairingEnded(Fault)` clears pairing without marking expired.
    h.start_pairing(260_000);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(true, 120, &[], None, 260_100, 260_100);
    h.bt_event(false, 0, &[], Some("BlueZ fault"), 261_000, 261_000);
    h.pairing_ended(BtPairingEndReason::Fault, 261_000);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.session.is_expired());
    assert!(!h.subsys.is_bt_pairing_active());
}

#[test]
fn walkup4_same_phone_repair_exits_pairing_cancels_bt_flushes_coex_and_arms_hold() {
    let mut h = BtHarness::new();
    let existing = vec![make_bt_device(
        "02:00:00:00:00:aa",
        "Alex's iPhone",
        true,
        false,
    )];
    let dropped = vec![make_bt_device(
        "02:00:00:00:00:AA",
        "Alex's iPhone",
        false,
        false,
    )];
    let repaired = vec![make_bt_device(
        "02:00:00:00:00:AA",
        "Alex's iPhone",
        true,
        false,
    )];
    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", true, false)]);

    h.start_pairing(0);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(false, 0, &existing, None, 3_000, 3_000);
    assert!(h.engine.frame().pairing.session.is_active());

    h.bt_event(true, 120, &dropped, None, 3_200, 3_200);
    assert!(h.engine.frame().pairing.session.is_active());

    h.radio_priority(true, 3_300);
    h.subsys.outbox_hal.clear();
    h.subsys.outbox_continuity.clear();

    // Authoritative Layer-1 same-phone re-pair (`repaired: true`) exits pairing cleanly.
    h.bt_event(true, 95, &repaired, None, 5_000, 5_000);
    let outcome = h.device_bonded("02:00:00:00:00:aa", "Alex's iPhone", true, 5_000, 5_000);
    assert_eq!(outcome.paired_mac.as_deref(), Some("02:00:00:00:00:AA"));
    assert_eq!(outcome.paired_name.as_deref(), Some("Alex's iPhone"));
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.subsys.is_bt_pairing_active());
    assert!(
        h.subsys
            .outbox_hal
            .iter()
            .any(|c| matches!(c, HalCommand::BtCancelPairing))
    );
    assert!(!h.subsys.outbox_hal.iter().any(|c| matches!(
        c,
        HalCommand::SetRadioCoex {
            wifi_priority: true
        }
    )));
    assert_eq!(
        h.subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::ConnectSession {
            bt_mac: Some("02:00:00:00:00:AA".into()),
        }]
    );
    h.subsys.outbox_hal.clear();

    h.radio_priority(true, 5_400);
    assert!(h.subsys.outbox_hal.is_empty());
    h.bt_event(false, 0, &dropped, None, 6_000, 6_000);
    assert!(h.subsys.outbox_hal.iter().any(|c| matches!(
        c,
        HalCommand::SetRadioCoex {
            wifi_priority: true
        }
    )));
    assert!(h.engine.is_device_carplay_connecting(0));

    h.start_pairing(10_000);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(
        false,
        0,
        &dropped,
        Some("Bluetooth adapter unavailable"),
        10_200,
        10_200,
    );
    h.pairing_ended(BtPairingEndReason::Fault, 10_200);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.subsys.is_bt_pairing_active());
}

#[test]
fn rapid_cancel_try_again_preserves_pair_coex_1_and_fault_still_aborts_pre_ack_grace() {
    let mut h = BtHarness::new();

    // Active discoverable pairing session (`last_discoverable == true`).
    h.start_pairing(0);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(true, 120, &[], None, 100, 100);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());

    // Kodo cancels / locally expires, then driver immediately taps "Try Again" BEFORE `mzdd`
    // replies to the earlier `CmdBtCancelPairing`.
    h.cancel_pairing(true, 500);
    h.subsys.on_set_pairing_mode(false);
    h.start_pairing(550);
    h.subsys.on_set_pairing_mode(true);
    h.subsys.outbox_continuity.clear();
    h.subsys.outbox_hal.clear();

    // Stale `Bluetooth(false)` + `BtPairingEnded(Cancelled)` from the earlier cancel arrive inside
    // `PAIRING_ACK_GRACE`: must NOT drop `subsys.is_bt_pairing_active()` or Kodo's new session.
    h.bt_event(false, 0, &[], None, 580, 580);
    h.pairing_ended(BtPairingEndReason::Cancelled, 580);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.session.is_expired());
    assert!(
        !h.subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetPairingMode { active: false }))
    );

    // BlueZ confirms the new session 300 ms later: both `subsys` (`PAIR_COEX_1`) and Kodo agree.
    h.bt_event(true, 120, &[], None, 850, 850);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());
    h.radio_priority(true, 860);
    assert!(
        h.subsys.outbox_hal.is_empty(),
        "PAIR_COEX_1 must remain active (zero Wi-Fi priority leak during confirmed retry)"
    );

    // Immediate re-pair right after a bond also ignores stale `BtPairingEnded(Bonded)` during grace.
    let phone = make_bt_device("11:22:33:44:55:66", "Passenger iPhone", true, false);
    h.device_bonded(&phone.address, &phone.name, true, 1_000, 1_000);
    h.start_pairing(1_050);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(false, 0, &[phone], None, 1_080, 1_080);
    h.pairing_ended(BtPairingEndReason::Bonded, 1_080);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());

    // Conversely, `BtPairingEnded(Fault)` during `pre_ack_grace` MUST abort immediately.
    h.pairing_ended(BtPairingEndReason::Fault, 1_200);
    assert!(!h.subsys.is_bt_pairing_active());
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.session.is_expired());
}

#[test]
fn wave8_forget_last_bt_device_detects_sole_vs_multi_phone_case_insensitively() {
    let phone_a = make_bt_device("02:00:00:00:00:AA", "Phone A", false, false);
    let phone_b = make_bt_device("02:00:00:00:00:BB", "Phone B", false, false);
    assert!(is_forgetting_last_bt_device(
        std::slice::from_ref(&phone_a),
        "02:00:00:00:00:aa",
    ));
    assert!(!is_forgetting_last_bt_device(
        &[phone_a, phone_b],
        "02:00:00:00:00:aa",
    ));
}

#[test]
fn wave10_pair_new_phone_while_phone_a_live_protects_bt_coex_and_blocks_hijack() {
    let mut h = BtHarness::new();
    h.engine.begin_cold_boot_reveal();
    for i in 1..=60 {
        h.engine.step(1.0 / 60.0, i as f64 / 60.0);
    }

    let phone_a = make_bt_device("02:00:00:00:00:17", "Alexander's iPhone", false, false);
    let phone_b_se = make_bt_device("02:00:00:00:00:5E", "iPhone", true, false);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), 9.9);
    h.connect_session("Alexander\u{2019}s iPhone", 10_000);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);

    let active_mac = resolve_active_carplay_bt_mac(
        std::slice::from_ref(&phone_a),
        None,
        h.subsys.last_carplay_device(),
        None,
    );
    assert_eq!(active_mac.as_deref(), Some("02:00:00:00:00:17"));

    h.start_pairing(0);
    h.subsys.on_set_pairing_mode(true);
    h.subsys
        .on_disconnect_carplay_session(active_mac, false, true, 40_470, &mut h.engine, 40.47);
    h.subsys.push_hal(HalCommand::BtStartPairing);
    h.subsys.outbox_hal.clear();
    h.subsys.outbox_continuity.clear();

    h.bt_event(true, 120, std::slice::from_ref(&phone_a), None, 200, 40_670);

    let both_phones = vec![phone_a, phone_b_se];
    h.bt_event(true, 111, &both_phones, None, 8_398, 48_868);
    let out = h.device_bonded("02:00:00:00:00:5E", "iPhone", true, 8_398, 48_868);
    assert_eq!(out.paired_mac.as_deref(), Some("02:00:00:00:00:5E"));
    assert_eq!(out.paired_name.as_deref(), Some("iPhone"));

    assert_eq!(
        h.subsys.outbox_hal.drain(..).collect::<Vec<_>>(),
        vec![
            HalCommand::BtCancelPairing,
            HalCommand::SetRadioCoex {
                wifi_priority: false,
            },
        ]
    );
    assert_eq!(
        h.subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::ConnectSession {
            bt_mac: Some("02:00:00:00:00:5E".into()),
        }]
    );
    assert_eq!(h.engine.frame().carplay.device_name.as_str(), "iPhone");

    h.radio_priority(true, 49_088);
    assert!(h.subsys.outbox_hal.is_empty());

    h.connect_session("Alexander\u{2019}s iPhone", 49_587);
    assert_ne!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.subsys.is_carplay_backgrounded());
    assert!(h.subsys.is_pairing_handoff_active());
    assert!(h.subsys.outbox_hal.is_empty());

    h.subsys.tick(51_400, &mut h.engine, 51.4);
    assert_eq!(
        h.subsys.outbox_hal.drain(..).collect::<Vec<_>>(),
        vec![HalCommand::SetRadioCoex {
            wifi_priority: true,
        }]
    );

    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(false), 51.9);
    h.connect_session("iPhone", 52_000);
    assert!(h.subsys.is_pending_carplay_foreground());
    assert_eq!(h.engine.frame().screen, Screen::Home);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), 52.45);
    assert!(
        h.subsys
            .on_video_stream_live(true, 52_450, &mut h.engine, 52.45)
    );
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(!h.subsys.is_pending_carplay_foreground());
    assert!(!h.subsys.is_pairing_handoff_active());
}

#[test]
fn wave10_hotswap_resolves_live_phone_mac_when_bt_acl_off_and_target_bt_on() {
    let phone_a = make_bt_device("02:00:00:00:00:17", "Alexander's iPhone", false, false);
    let phone_b = make_bt_device("02:00:00:00:00:5E", "iPhone", true, false);
    let devices = vec![phone_a.clone(), phone_b.clone()];

    assert_eq!(
        resolve_active_carplay_bt_mac(
            &devices,
            None,
            Some("Alexander\u{2019}s iPhone"),
            Some("02:00:00:00:00:5e"),
        )
        .as_deref(),
        Some("02:00:00:00:00:17")
    );
    assert_eq!(
        resolve_active_carplay_bt_mac(&devices, None, None, Some("02:00:00:00:00:5E")).as_deref(),
        Some("02:00:00:00:00:17")
    );

    let phone_c = make_bt_device("02:00:00:00:00:CC", "Guest Phone", false, false);
    let three = vec![phone_a, phone_b, phone_c];
    assert_eq!(
        resolve_active_carplay_bt_mac(
            &three,
            Some("02:00:00:00:00:17"),
            None,
            Some("02:00:00:00:00:5E"),
        )
        .as_deref(),
        Some("02:00:00:00:00:17")
    );
}

#[test]
fn boot_cached_paired_phone_hydrates_frame0_and_reconciles_on_bt_ready() {
    let settings = GuestSettings {
        cached_paired_devices: vec![CachedPairedDevice {
            name: "Alexander's iPhone".into(),
            address: "02:00:00:00:00:AA".into(),
        }],
        ..Default::default()
    };

    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    hydrate_kodo_and_subsys_from_settings(&settings, &mut engine, &mut subsys);
    assert_eq!(engine.paired_devices().len(), 1);
    assert_eq!(
        engine.paired_devices()[0].name.as_str(),
        "Alexander's iPhone"
    );
    assert_eq!(
        engine.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );
    assert_eq!(engine.frame().carplay.status, CarPlayLinkStatus::Connecting);

    // Early non-ready or faulted empty BlueZ snapshots preserve Frame-0 hydrated phones.
    assert!(should_preserve_hydrated_bt_cache(
        true,
        &[],
        false,
        false,
        None
    ));
    assert!(should_preserve_hydrated_bt_cache(
        true,
        &[],
        false,
        false,
        Some("Bluetooth initializing")
    ));
    assert!(should_preserve_hydrated_bt_cache(
        true,
        &[],
        false,
        true,
        Some("BlueZ adapter fault")
    ));

    // Authoritative `bt_ready == true && fault.is_none()` reconciles immediately (even when empty).
    assert!(!should_preserve_hydrated_bt_cache(
        true,
        &[],
        false,
        true,
        None
    ));
    assert!(!should_preserve_hydrated_bt_cache(
        false,
        &[],
        false,
        false,
        None
    ));
    assert!(!should_preserve_hydrated_bt_cache(
        true,
        &[],
        true,
        false,
        None
    ));

    let live_devs = vec![
        make_bt_device("02:00:00:00:00:BB", "Passenger iPhone", false, false),
        make_bt_device("02:00:00:00:00:aa", "Alexander's iPhone", true, false),
    ];
    assert!(!should_preserve_hydrated_bt_cache(
        true, &live_devs, false, true, None
    ));
    assert!(should_sync_bt_disk_cache(true, None, &live_devs));
    let cached_out = bt_devices_to_cached(&live_devs, CachedPrimaryHint::default());
    assert_eq!(cached_out.len(), 2);
    assert_eq!(cached_out[0].name, "Alexander's iPhone");
    assert_eq!(cached_out[0].address, "02:00:00:00:00:AA");

    assert!(!should_sync_bt_disk_cache(false, None, &[]));
    assert!(should_sync_bt_disk_cache(true, None, &[]));
    assert!(!should_sync_bt_disk_cache(true, Some("fault"), &[]));
    assert!(should_sync_bt_disk_cache(false, None, &live_devs));
}

#[test]
fn ssp_request_b_during_reverse_does_not_reject_brand_new_pending_ssp_addr() {
    let mut engine = KodoEngine::new_live();
    let mut pending_ssp_addr = Some("AA:AA".to_string());
    assert_eq!(pending_ssp_addr.as_deref(), Some("AA:AA"));
    apply_bt_ssp_to_kodo(&mut engine, "Phone A", 111_111, 1.0);
    let _ = engine.drain_actions().count();

    engine.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_OIL_PRESSURE,
            ..Default::default()
        }),
        1.1,
    );
    assert_eq!(
        engine.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    engine.handle_input(KodoInput::ReverseChanged { engaged: true }, 1.2);
    engine.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: 0,
            ..Default::default()
        }),
        1.25,
    );
    let _ = engine.drain_actions().count();

    pending_ssp_addr = Some("BB:BB".to_string());
    apply_bt_ssp_to_kodo(&mut engine, "Phone B", 222_222, 1.3);

    for act in engine.drain_actions() {
        if let KodoAction::RespondSspConfirm { accepted } = act {
            let addr = pending_ssp_addr.take();
            panic!(
                "brand-new BtSspRequest(B) must NEVER emit RespondSspConfirm(accepted={accepted}) for addr={addr:?}"
            );
        }
    }
    assert_eq!(pending_ssp_addr.as_deref(), Some("BB:BB"));

    engine.handle_input(KodoInput::ReverseChanged { engaged: false }, 1.4);
    assert!(matches!(
        engine.frame().confirm.active,
        Some(ConfirmKind::SspPasskey {
            passkey: 222_222,
            device_name,
        }) if device_name.as_str() == "Phone B"
    ));
    engine.handle_input(KodoInput::CommanderRotate(1), 1.5);
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.55);
    let mut responded = None;
    for act in engine.drain_actions() {
        if let KodoAction::RespondSspConfirm { accepted } = act {
            responded = Some((pending_ssp_addr.take(), accepted));
        }
    }
    assert_eq!(responded, Some((Some("BB:BB".to_string()), true)));
}

#[test]
fn forget_device_plan_preserves_active_wireless_and_wired_usb_carplay() {
    let phone_a = make_bt_device("02:00:00:00:00:AA", "Alex's iPhone", false, false);
    let phone_b = make_bt_device("02:00:00:00:00:BB", "Bob's iPhone", true, false);
    let both = [phone_a.clone(), phone_b.clone()];
    let wireless_a = ActiveCarPlayTransport::Wireless {
        bt_mac: Some("02:00:00:00:00:AA".into()),
    };

    // 1. Active wireless Phone A (authoritative bt_mac), forget unrelated Phone B (even with BT ACL):
    //    must keep Phone A's video, MAC tracking, and Continuity session completely untouched.
    let plan_b = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_b.address,
        name: &phone_b.name,
        dev_bt_connected: true,
        forgetting_last: false,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: true,
            video_live: true,
            transport: &wireless_a,
            last_active_mac: Some("02:00:00:00:00:AA"),
            device_name: Some("Alex\u{2019}s iPhone"),
        },
        active_connect_mac: None,
        explicit_target: PendingTargetState::None,
        pairing_handoff: PendingTargetState::None,
        devices: &both,
    });
    assert_eq!(plan_b.scope, ForgetCarPlayScope::Unrelated);
    assert_eq!(
        plan_b.continuity,
        ForgetContinuityPlan::ForgetDevice(ForgetCarPlayScope::Unrelated)
    );
    assert!(!plan_b.clear_active_connect_mac);
    assert!(!plan_b.clear_last_active_carplay_mac);
    assert!(!plan_b.teardown_local_video);

    // 2. Same wireless session when cprxd omits bt_mac: normalized curly-apostrophe name match
    //    keeps Phone B Unrelated and still classifies Phone A as ActiveSession.
    let wireless_no_mac = ActiveCarPlayTransport::Wireless { bt_mac: None };
    let plan_b_no_mac = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_b.address,
        name: &phone_b.name,
        dev_bt_connected: true,
        forgetting_last: false,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: true,
            video_live: true,
            transport: &wireless_no_mac,
            last_active_mac: None,
            device_name: Some("Alex\u{2019}s iPhone"),
        },
        active_connect_mac: None,
        explicit_target: PendingTargetState::None,
        pairing_handoff: PendingTargetState::None,
        devices: &both,
    });
    assert_eq!(plan_b_no_mac.scope, ForgetCarPlayScope::Unrelated);
    assert!(!plan_b_no_mac.teardown_local_video);

    let plan_a = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_a.address,
        name: &phone_a.name,
        dev_bt_connected: false,
        forgetting_last: false,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: true,
            video_live: true,
            transport: &wireless_a,
            last_active_mac: Some("02:00:00:00:00:AA"),
            device_name: Some("Alex\u{2019}s iPhone"),
        },
        active_connect_mac: None,
        explicit_target: PendingTargetState::None,
        pairing_handoff: PendingTargetState::None,
        devices: &both,
    });
    assert_eq!(plan_a.scope, ForgetCarPlayScope::ActiveSession);
    assert_eq!(
        plan_a.continuity,
        ForgetContinuityPlan::ForgetDevice(ForgetCarPlayScope::ActiveSession)
    );
    assert!(plan_a.clear_last_active_carplay_mac);
    assert!(plan_a.teardown_local_video);

    // 3. Duplicate display names ("iPhone" x2) without bt_mac disambiguate via last_active_mac.
    let dup_a = make_bt_device("02:00:00:00:00:AA", "iPhone", false, false);
    let dup_b = make_bt_device("02:00:00:00:00:BB", "iPhone", false, false);
    let dup_both = [dup_a, dup_b];
    let plan_dup_b = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: "02:00:00:00:00:BB",
        name: "iPhone",
        dev_bt_connected: false,
        forgetting_last: false,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: true,
            video_live: true,
            transport: &wireless_no_mac,
            last_active_mac: Some("02:00:00:00:00:AA"),
            device_name: Some("iPhone"),
        },
        active_connect_mac: None,
        explicit_target: PendingTargetState::None,
        pairing_handoff: PendingTargetState::None,
        devices: &dup_both,
    });
    assert_eq!(plan_dup_b.scope, ForgetCarPlayScope::Unrelated);
    assert!(!plan_dup_b.teardown_local_video);

    // 4. Wired USB CarPlay active: forgetting even the SOLE paired BT phone MUST stay Unrelated
    //    and send ForgetDevice (NEVER ClearPairings) with zero video teardown; any stale
    //    last_active_mac pointing at the forgotten phone is also cleared so it cannot linger.
    let plan_usb = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_a.address,
        name: &phone_a.name,
        dev_bt_connected: true,
        forgetting_last: true,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: true,
            video_live: true,
            transport: &ActiveCarPlayTransport::WiredUsb,
            last_active_mac: Some(&phone_a.address),
            device_name: Some("Alex's iPhone"),
        },
        active_connect_mac: None,
        explicit_target: PendingTargetState::None,
        pairing_handoff: PendingTargetState::None,
        devices: std::slice::from_ref(&phone_a),
    });
    assert_eq!(plan_usb.scope, ForgetCarPlayScope::Unrelated);
    assert_eq!(
        plan_usb.continuity,
        ForgetContinuityPlan::ForgetDevice(ForgetCarPlayScope::Unrelated)
    );
    assert!(plan_usb.clear_last_active_carplay_mac);
    assert!(!plan_usb.teardown_local_video);

    // 5. resolve_live_session_bt_mac returns None for WiredUsb, prefers authoritative wireless
    //    bt_mac over duplicate display names, and breaks duplicate-name ties via tracked_mac.
    assert_eq!(
        resolve_live_session_bt_mac(
            &ActiveCarPlayTransport::WiredUsb,
            &both,
            Some("02:00:00:00:00:BB"),
            Some("Bob's iPhone"),
        ),
        None
    );
    assert_eq!(
        resolve_live_session_bt_mac(&wireless_a, &dup_both, None, Some("iPhone")).as_deref(),
        Some("02:00:00:00:00:AA")
    );
    assert_eq!(
        resolve_live_session_bt_mac(
            &wireless_no_mac,
            &dup_both,
            Some("02:00:00:00:00:AA"),
            Some("iPhone"),
        )
        .as_deref(),
        Some("02:00:00:00:00:AA")
    );
}

#[test]
fn forget_device_plan_handles_last_phone_and_mid_connect_targets() {
    let phone_a = make_bt_device("02:00:00:00:00:AA", "Alex's iPhone", false, false);
    let phone_b = make_bt_device("02:00:00:00:00:BB", "Bob's iPhone", true, false);
    let both = [phone_a.clone(), phone_b.clone()];
    let none_transport = ActiveCarPlayTransport::None;

    // 1. Phone A mid-connect: forgetting unrelated Phone B preserves Phone A's connect tracking.
    let plan_mid_b = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_b.address,
        name: &phone_b.name,
        dev_bt_connected: true,
        forgetting_last: false,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: false,
            video_live: false,
            transport: &none_transport,
            last_active_mac: None,
            device_name: None,
        },
        active_connect_mac: Some("02:00:00:00:00:AA"),
        explicit_target: PendingTargetState::OtherDevice,
        pairing_handoff: PendingTargetState::OtherDevice,
        devices: &both,
    });
    assert_eq!(plan_mid_b.scope, ForgetCarPlayScope::Unrelated);
    assert_eq!(
        plan_mid_b.continuity,
        ForgetContinuityPlan::ForgetDevice(ForgetCarPlayScope::Unrelated)
    );
    assert!(!plan_mid_b.clear_active_connect_mac);
    assert!(!plan_mid_b.teardown_local_video);

    // 2. Forgetting Phone A itself while mid-connect cancels PendingConnect cleanly.
    let plan_mid_a = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_a.address,
        name: &phone_a.name,
        dev_bt_connected: false,
        forgetting_last: false,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: false,
            video_live: false,
            transport: &none_transport,
            last_active_mac: None,
            device_name: None,
        },
        active_connect_mac: Some("02:00:00:00:00:AA"),
        explicit_target: PendingTargetState::MatchesDevice,
        pairing_handoff: PendingTargetState::MatchesDevice,
        devices: &both,
    });
    assert_eq!(plan_mid_a.scope, ForgetCarPlayScope::PendingConnect);
    assert_eq!(
        plan_mid_a.continuity,
        ForgetContinuityPlan::ForgetDevice(ForgetCarPlayScope::PendingConnect)
    );
    assert!(plan_mid_a.clear_active_connect_mac);
    assert!(!plan_mid_a.teardown_local_video);

    // 3. Forgetting the last paired phone when idle sends ClearPairings (force_local_teardown=false).
    let plan_last_idle = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_a.address,
        name: &phone_a.name,
        dev_bt_connected: false,
        forgetting_last: true,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: false,
            video_live: false,
            transport: &none_transport,
            last_active_mac: Some("02:00:00:00:00:AA"),
            device_name: None,
        },
        active_connect_mac: None,
        explicit_target: PendingTargetState::None,
        pairing_handoff: PendingTargetState::None,
        devices: std::slice::from_ref(&phone_a),
    });
    assert_eq!(plan_last_idle.scope, ForgetCarPlayScope::Unrelated);
    assert_eq!(
        plan_last_idle.continuity,
        ForgetContinuityPlan::ClearPairings {
            force_local_teardown: false,
        }
    );
    assert!(plan_last_idle.clear_last_active_carplay_mac);
    assert!(!plan_last_idle.teardown_local_video);

    // 4. Forgetting the last paired phone when it IS the active wireless session sends
    //    ClearPairings (force_local_teardown=true) and tears down local video.
    let wireless_renamed = ActiveCarPlayTransport::Wireless { bt_mac: None };
    let plan_last_live = plan_forget_paired_device(ForgetDeviceMatchInput {
        addr: &phone_a.address,
        name: &phone_a.name,
        dev_bt_connected: false,
        forgetting_last: true,
        active_session: ActiveCarPlaySessionSnapshot {
            session_live: true,
            video_live: true,
            transport: &wireless_renamed,
            last_active_mac: None,
            device_name: Some("Alex's Renamed iPhone"),
        },
        active_connect_mac: None,
        explicit_target: PendingTargetState::None,
        pairing_handoff: PendingTargetState::None,
        devices: std::slice::from_ref(&phone_a),
    });
    assert_eq!(plan_last_live.scope, ForgetCarPlayScope::ActiveSession);
    assert_eq!(
        plan_last_live.continuity,
        ForgetContinuityPlan::ClearPairings {
            force_local_teardown: true,
        }
    );
    assert!(plan_last_live.clear_last_active_carplay_mac);
    assert!(plan_last_live.teardown_local_video);
}

#[test]
fn bt_device_bonded_and_cache_hydration_preserve_sticky_primary_across_bluez_order() {
    let mut h = BtHarness::new();
    let mac_se = StackStr::from_str_trunc("58:E2:00:00:00:01");
    let mac_17 = StackStr::from_str_trunc("E4:53:00:00:00:17");

    // 1. Cold-boot cache hydration seeds preferred primary from slot 0 (MRU Alexander's iPhone),
    //    so when BlueZ later emits alphabetically sorted devices, slot 1 stays primary!
    let settings = GuestSettings {
        cached_paired_devices: vec![
            CachedPairedDevice {
                name: "Alexander's iPhone".to_string(),
                address: "E4:53:00:00:00:17".to_string(),
            },
            CachedPairedDevice {
                name: "iPhone SE".to_string(),
                address: "58:E2:00:00:00:01".to_string(),
            },
        ],
        ..Default::default()
    };
    hydrate_kodo_and_subsys_from_settings(&settings, &mut h.engine, &mut h.subsys);
    assert_eq!(h.engine.primary_display_device_index(), Some(0));
    assert_eq!(
        h.engine.preferred_primary_name(),
        Some("Alexander's iPhone")
    );

    let bluez_alpha = vec![
        make_bt_device("58:E2:00:00:00:01", "iPhone SE", false, false),
        make_bt_device("E4:53:00:00:00:17", "Alexander's iPhone", false, false),
    ];
    h.bt_event(false, 0, &bluez_alpha, None, 1000, 1000);
    assert_eq!(h.engine.primary_display_device_index(), Some(1));
    assert_eq!(
        h.engine.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );

    // 2. BtPairingSync::on_device_bonded forwards paired_mac + paired_name so duplicate-named
    //    newly bonded phones hold 30 s and stay sticky on slot 1 after expiry.
    let mut h2 = BtHarness::new();
    h2.engine.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone", false, false),
            PairedDeviceUi::new("iPhone", false, false),
        ],
        &[mac_se, mac_17],
    );
    let outcome = h2.pairing.on_device_bonded(
        BtDeviceBondedInput {
            mac: "e4:53:00:00:00:17",
            name: "iPhone",
            connected: true,
        },
        make_clock(h2.t0, 2000, 2.0),
        &mut h2.subsys,
        &mut h2.engine,
    );
    assert_eq!(outcome.paired_mac.as_deref(), Some("E4:53:00:00:00:17"));
    assert!(!h2.engine.is_device_carplay_connecting(0));
    assert!(h2.engine.is_device_carplay_connecting(1));
    assert_eq!(h2.engine.primary_display_device_index(), Some(1));

    // Advance 15 s (still inside 30 s fresh-pair hold), then past 30 s (sticky primary remains 1).
    let dt = 1.0 / 60.0;
    for i in 0..900 {
        h2.engine.step(dt, 2.0 + f64::from(i) * f64::from(dt));
    }
    assert!(h2.engine.is_device_carplay_connecting(1));
    for i in 900..1860 {
        h2.engine.step(dt, 2.0 + f64::from(i) * f64::from(dt));
    }
    assert!(!h2.engine.is_device_carplay_connecting(1));
    assert_eq!(h2.engine.primary_display_device_index(), Some(1));
}

#[test]
fn bt_disk_cache_sync_disambiguates_duplicate_macs_folds_apostrophes_and_isolates_wired_usb() {
    // 1. Duplicate-named paired phones ("iPhone" x2): MAC hint promotes slot 1 (E4:53:...) to [0].
    let dup_devs = vec![
        make_bt_device("58:E2:00:00:00:01", "iPhone", false, false),
        make_bt_device("E4:53:00:00:00:17", "iPhone", false, false),
    ];
    let cached_dup = bt_devices_to_cached(
        &dup_devs,
        CachedPrimaryHint {
            preferred_mac: Some("e4:53:00:00:00:17"),
            preferred_name: Some("iPhone"),
            fallback_mac: Some("58:E2:00:00:00:01"),
            fallback_name: Some("iPhone"),
        },
    );
    assert_eq!(cached_dup[0].address, "E4:53:00:00:00:17");
    assert_eq!(cached_dup[1].address, "58:E2:00:00:00:01");

    // 2. Curly apostrophe (\u{2019}) matches ASCII (') cleanly in bt_devices_to_cached.
    let apos_devs = vec![
        make_bt_device("58:E2:00:00:00:01", "iPhone SE", false, false),
        make_bt_device("E4:53:00:00:00:17", "Alexander's iPhone", false, false),
    ];
    let cached_apos = bt_devices_to_cached(
        &apos_devs,
        CachedPrimaryHint {
            preferred_mac: None,
            preferred_name: Some("Alexander\u{2019}s iPhone"),
            fallback_mac: None,
            fallback_name: Some("iPhone SE"),
        },
    );
    assert_eq!(cached_apos[0].address, "E4:53:00:00:00:17");
    assert_eq!(cached_apos[0].name, "Alexander's iPhone");

    // 3. Fresh-pair / explicit-connect sticky primary on Kodo overrides an earlier CarPlay session
    //    (even if subsys.last_carplay_device() still points to Phone A) when syncing disk cache!
    let mut h = BtHarness::new();
    h.bt_event(false, 0, &apos_devs, None, 1000, 1000);
    h.subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".to_string()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("58:E2:00:00:00:01".to_string()),
            session_id: 1,
        },
        1500,
        &mut h.engine,
        1.5,
    );
    assert_eq!(h.subsys.last_carplay_device(), Some("iPhone SE"));
    assert_eq!(h.engine.preferred_primary_mac(), Some("58:E2:00:00:00:01"));
    // Fresh bond on Alexander's iPhone updates Kodo sticky primary immediately:
    h.pairing.on_device_bonded(
        BtDeviceBondedInput {
            mac: "E4:53:00:00:00:17",
            name: "Alexander's iPhone",
            connected: false,
        },
        make_clock(h.t0, 2000, 2.0),
        &mut h.subsys,
        &mut h.engine,
    );
    let cached_after_bond = bt_devices_to_cached(
        &apos_devs,
        CachedPrimaryHint {
            preferred_mac: h.engine.preferred_primary_mac(),
            preferred_name: h.engine.preferred_primary_name(),
            fallback_mac: Some("58:E2:00:00:00:01"),
            fallback_name: Some("iPhone SE"),
        },
    );
    assert_eq!(cached_after_bond[0].address, "E4:53:00:00:00:17");

    // 4. Wired USB CarPlay live edge MUST NOT promote or overwrite cached_paired_devices[0], even
    //    when sharing a paired phone's exact name, while Wireless CarPlay DOES promote by MAC!
    let dir = std::env::temp_dir().join(format!(
        "greenlight-bt-cache-wired-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut storage = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    storage.sync_cached_paired_devices(&[
        CachedPairedDevice {
            name: "iPhone".to_string(),
            address: "58:E2:00:00:00:01".to_string(),
        },
        CachedPairedDevice {
            name: "iPhone".to_string(),
            address: "E4:53:00:00:00:17".to_string(),
        },
    ]);
    let mut eng = KodoEngine::new_live();
    eng.set_preferred_primary_device(Some("58:E2:00:00:00:01"), Some("iPhone"));

    // Wired USB with duplicate name MUST return false and leave slot 0 untouched!
    assert!(!maybe_promote_cached_carplay_device(
        &ActiveCarPlayTransport::WiredUsb,
        None,
        Some("iPhone"),
        &eng,
        &mut storage,
    ));
    assert_eq!(
        storage.settings().cached_paired_devices[0].address,
        "58:E2:00:00:00:01"
    );

    // Wireless CarPlay on duplicate-named slot 1 promotes E4:53:... to slot 0 cleanly!
    assert!(maybe_promote_cached_carplay_device(
        &ActiveCarPlayTransport::Wireless {
            bt_mac: Some("E4:53:00:00:00:17".to_string()),
        },
        Some("E4:53:00:00:00:17"),
        Some("iPhone"),
        &eng,
        &mut storage,
    ));
    assert_eq!(
        storage.settings().cached_paired_devices[0].address,
        "E4:53:00:00:00:17"
    );

    // Curly apostrophe name promotion matches ASCII entry without duplicating or corrupting MAC.
    storage.sync_cached_paired_devices(&[
        CachedPairedDevice {
            name: "iPhone SE".to_string(),
            address: "58:E2:00:00:00:01".to_string(),
        },
        CachedPairedDevice {
            name: "Alexander's iPhone".to_string(),
            address: "E4:53:00:00:00:17".to_string(),
        },
    ]);
    assert!(storage.promote_cached_paired_device(None, Some("Alexander\u{2019}s iPhone")));
    assert_eq!(storage.settings().cached_paired_devices.len(), 2);
    assert_eq!(
        storage.settings().cached_paired_devices[0].address,
        "E4:53:00:00:00:17"
    );
    assert_eq!(
        storage.settings().cached_paired_devices[0].name,
        "Alexander's iPhone"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pairing_ack_grace_covers_8s_hci_page_and_aborts_immediately_on_fault() {
    assert_eq!(PAIRING_ACK_GRACE, Duration::from_secs(9));
    let mut h = BtHarness::new();
    let phone_a = make_bt_device("02:00:00:00:00:17", "Driver iPhone", false, false);
    let phone_b = make_bt_device("02:00:00:00:00:18", "Work iPhone", false, false);
    let devs = [phone_a, phone_b];
    h.bt_event(false, 0, &devs, None, 0, 0);

    // 1. BlueZ confirm delayed past 5.12 s BR/EDR HCI page (4.5 s and 7.5 s) stays alive inside 9 s grace.
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), 1.0);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), 1.1);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Right), 1.15);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Right), 1.18);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    let _ = h.engine.drain_actions().count();

    h.start_pairing(1_200);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(false, 0, &devs, None, 5_700, 5_700); // +4.5 s (would fail old 4 s grace)
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());

    h.bt_event(false, 0, &devs, None, 8_700, 8_700); // +7.5 s (inside mzdd 8 s confirm window)
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());

    // BlueZ confirms Discoverable=true at +7.8 s -> session confirmed cleanly.
    h.bt_event(true, 120, &devs, None, 9_000, 9_000);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.session.is_active());

    // 2. Explicit fault during pre-ack grace STILL aborts immediately at +150 ms (never waits 9 s).
    h.cancel_pairing(false, 10_000);
    h.subsys.on_set_pairing_mode(false);
    h.bt_event(false, 0, &devs, None, 10_100, 10_100);
    h.start_pairing(11_000);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(
        false,
        0,
        &devs,
        Some("dbus error org.bluez.Error.Busy: "),
        11_150,
        11_150,
    );
    assert!(!h.subsys.is_bt_pairing_active());
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(!h.engine.frame().pairing.horizon.is_pairing_open());
}

#[test]
fn transient_bt_notice_formatting_and_post_cancel_suppression() {
    // Real `mzdd` wire semantics (`bt_ready == false` whenever `fault.is_some()`) AND
    // forward-compatible `bt_ready == true` transient faults must classify accurately.
    assert_eq!(
        classify_bt_fault(false, "dbus error org.bluez.Error.Busy: "),
        BtFaultKind::TransientPairing
    );
    assert_eq!(
        classify_bt_fault(true, "dbus error org.bluez.Error.Busy: "),
        BtFaultKind::TransientPairing
    );
    assert_eq!(
        classify_bt_fault(false, "dbus error org.bluez.Error.InProgress: "),
        BtFaultKind::TransientPairing
    );
    assert_eq!(
        classify_bt_fault(false, "dbus timeout"),
        BtFaultKind::TransientPairing
    );
    assert_eq!(
        classify_bt_fault(false, "Bluetooth adapter powered off"),
        BtFaultKind::TransientPairing
    );
    assert_eq!(
        classify_bt_fault(false, "Bluetooth adapter (hci0) unavailable"),
        BtFaultKind::PersistentHardware
    );
    assert_eq!(
        classify_bt_fault(false, "Bluetooth D-Bus service unavailable"),
        BtFaultKind::PersistentHardware
    );
    assert_eq!(
        classify_bt_fault(false, "no bluez adapter"),
        BtFaultKind::PersistentHardware
    );
    assert_eq!(
        classify_bt_fault(
            false,
            "dbus error org.freedesktop.DBus.Error.ServiceUnknown: org.bluez"
        ),
        BtFaultKind::PersistentHardware
    );
    assert_eq!(
        classify_bt_fault(false, "dbus disconnected"),
        BtFaultKind::PersistentHardware
    );

    assert_eq!(
        format_transient_pairing_notice("dbus error org.bluez.Error.Busy: "),
        "Bluetooth busy, try pairing again"
    );
    assert_eq!(
        format_transient_pairing_notice("org.bluez.Error.InProgress"),
        "Bluetooth busy, try pairing again"
    );
    assert_eq!(
        format_transient_pairing_notice("dbus timeout"),
        "Bluetooth busy, try pairing again"
    );
    assert_eq!(
        format_transient_pairing_notice("Bluetooth adapter powered off"),
        "Bluetooth radio off, try pairing again"
    );
    assert_eq!(
        format_transient_pairing_notice("dbus error org.bluez.Error.Failed: generic"),
        "Bluetooth pairing failed, try again"
    );
    assert_eq!(
        format_transient_pairing_notice("Bluetooth adapter unavailable"),
        "Bluetooth adapter unavailable"
    );

    let mut h = BtHarness::new();
    let phone_idle = make_bt_device("02:00:00:00:00:17", "Driver iPhone", false, false);
    h.start_pairing(1_000);
    h.subsys.on_set_pairing_mode(true);
    h.cancel_pairing(false, 1_100);
    h.subsys.on_set_pairing_mode(false);
    h.bt_event(
        false,
        0,
        std::slice::from_ref(&phone_idle),
        Some("dbus error org.bluez.Error.InProgress: "),
        1_150,
        1_150,
    );
    assert!(h.engine.frame().status_notice.is_empty());
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
}

#[test]
fn transient_bt_busy_fault_exits_pairing_without_sticky_carplay_unavailable() {
    let mut h = BtHarness::new();
    let phone_idle = make_bt_device("02:00:00:00:00:17", "Driver iPhone", false, false);
    let phone_work = make_bt_device("02:00:00:00:00:18", "Work iPhone", false, false);
    let phone_conn = make_bt_device("02:00:00:00:00:17", "Driver iPhone", true, false);
    let devs_idle = [phone_idle, phone_work.clone()];
    let devs_conn = [phone_conn, phone_work];
    h.bt_event(false, 0, &devs_idle, None, 0, 0);

    // Open Pairing Horizon from Device Horizon and hit BlueZ Error.Busy while bt_ready == true.
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), 1.0);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), 1.1);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Right), 1.15);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Right), 1.18);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    // Step springs so Pairing Horizon is visually bloomed before the transient fault exits it.
    for i in 0..30 {
        h.engine.step(1.0 / 60.0, 1.2 + f64::from(i) / 60.0);
    }
    let _ = h.engine.drain_actions().count();

    h.start_pairing(1_200);
    h.subsys.on_set_pairing_mode(true);
    let busy = Some("dbus error org.bluez.Error.Busy: ");
    h.bt_event(false, 0, &devs_idle, busy, 1_500, 1_500);
    // Outgoing dismiss latch preserves Active sapphire-ice visual session (zero gray flash!).
    assert!(h.engine.frame().pairing.visual_session.is_active());
    h.pairing_ended(BtPairingEndReason::Fault, 1_510);

    assert!(!h.subsys.is_bt_pairing_active());
    assert!(!h.engine.frame().pairing.horizon.is_pairing_open());
    assert!(h.engine.frame().pairing.horizon.is_device_horizon_open());
    assert!(!h.engine.frame().pairing.session.is_active());
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert!(h.engine.frame().carplay.fault_reason.is_empty());
    assert_eq!(
        h.engine.frame().status_notice.as_str(),
        "Bluetooth busy, try pairing again"
    );

    // Notice expires naturally; repeated stale mzdd snapshots carrying the same latched fault
    // string on phone ACL changes MUST NOT re-fire notices or paint "CarPlay Unavailable".
    for i in 0..300 {
        h.engine.step(1.0 / 60.0, 2.0 + f64::from(i) / 60.0);
    }
    assert!(h.engine.frame().status_notice.is_empty());
    h.bt_event(false, 0, &devs_conn, busy, 7_000, 7_000);
    assert!(h.engine.frame().status_notice.is_empty());
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert!(h.engine.frame().carplay.fault_reason.is_empty());

    // Back-to-back retry: a stale in-flight pre-command snapshot carrying the OLD latched fault
    // before mzdd processes CmdBtStartPairing MUST NOT kill the new pairing session; once mzdd
    // clears its latch (`fault: None`), a genuine second Error.Busy surfaces cleanly again!
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 8.0);
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    let _ = h.engine.drain_actions().count();
    h.start_pairing(8_000);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(false, 0, &devs_conn, busy, 8_020, 8_020);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    h.bt_event(false, 0, &devs_conn, None, 8_050, 8_050);
    assert!(h.subsys.is_bt_pairing_active());
    h.bt_event(false, 0, &devs_conn, busy, 8_500, 8_500);
    assert!(!h.subsys.is_bt_pairing_active());
    assert!(!h.engine.frame().pairing.horizon.is_pairing_open());
    assert_eq!(
        h.engine.frame().status_notice.as_str(),
        "Bluetooth busy, try pairing again"
    );
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
}

#[test]
fn pairing_fault_respects_reverse_and_out_of_order_ended_never_strands_ui() {
    let mut h = BtHarness::new();

    // 1. Out-of-order BtPairingEnded(Fault) without a prior faulted Bluetooth snapshot still
    //    exits Pairing Horizon cleanly (zero stranded blank screen, zero amber CarPlayFault).
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 0.5);
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    let _ = h.engine.drain_actions().count();
    h.start_pairing(500);
    h.subsys.on_set_pairing_mode(true);
    h.pairing_ended(BtPairingEndReason::Fault, 600);
    assert!(!h.engine.frame().pairing.horizon.is_pairing_open());
    assert!(!h.subsys.is_bt_pairing_active());
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert_eq!(
        h.engine.frame().status_notice.as_str(),
        "Bluetooth pairing failed, try again"
    );

    // 2. Transient pairing fault during active FMVSS 111 Reverse closes Pairing Horizon silently
    //    without leaving Screen::Reverse or flashing a status notice over the camera feed.
    h.engine.set_status_notice(None);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.0);
    assert!(h.engine.frame().pairing.horizon.is_pairing_open());
    let _ = h.engine.drain_actions().count();
    h.start_pairing(2_000);
    h.subsys.on_set_pairing_mode(true);
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, 2.1);
    assert_eq!(h.engine.frame().screen, Screen::Reverse);
    h.bt_event(
        false,
        0,
        &[],
        Some("dbus error org.bluez.Error.Busy: "),
        2_200,
        2_200,
    );
    assert_eq!(h.engine.frame().screen, Screen::Reverse);
    assert!(!h.engine.frame().pairing.horizon.is_pairing_open());
    assert!(h.engine.frame().status_notice.is_empty());
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    // Reverse over Home (where boot standby_mode defaults to Pairing) must NOT mark expired!
    assert!(!h.engine.frame().pairing.session.is_expired());
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, 2.3);
    assert_eq!(h.engine.frame().screen, Screen::Home);
    assert!(!h.engine.frame().pairing.session.is_expired());

    // Reverse over idle Home (horizon closed, boot standby_mode == StandbyMode::Pairing) must
    // also NOT mark `session.is_expired()` when `on_bt_pairing_failed` runs.
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, 2.4);
    assert_eq!(h.engine.frame().screen, Screen::Reverse);
    h.engine.on_bt_pairing_failed("Bluetooth busy");
    assert_eq!(h.engine.frame().screen, Screen::Reverse);
    assert!(!h.engine.frame().pairing.session.is_expired());
    assert!(h.engine.frame().status_notice.is_empty());
}

#[test]
fn standby_zero_phone_fault_preserves_pair_again_cta_and_dismisses_ssp_modal() {
    let mut h = BtHarness::new();

    // 1. On Screen::CarPlayStandby with 0 paired phones (StandbyMode::Pairing), real mzdd emits
    //    HalEvent::Bluetooth(bt_ready=false, fault=Error.Busy) followed immediately by
    //    HalEvent::BtPairingEnded(Fault): expired MUST stay true so "Pair Again" CTA renders!
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), 0.5);
    h.engine
        .set_pairing_state(true, 120.0, false, "Mazda Greenlight");
    assert_eq!(h.engine.frame().screen, Screen::CarPlayStandby);
    assert!(h.engine.frame().pairing.session.is_active());

    h.start_pairing(500);
    h.subsys.on_set_pairing_mode(true);
    let busy = Some("dbus error org.bluez.Error.Busy: ");
    h.bt_event(false, 0, &[], busy, 800, 800);
    h.pairing_ended(BtPairingEndReason::Fault, 810);

    assert_eq!(h.engine.frame().screen, Screen::CarPlayStandby);
    assert!(!h.engine.frame().pairing.session.is_active());
    assert!(
        h.engine.frame().pairing.session.is_expired(),
        "BtPairingEnded(Fault) must preserve expired=true on 0-phone CarPlayStandby for Pair Again CTA"
    );
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert_eq!(
        h.engine.frame().status_notice.as_str(),
        "Bluetooth busy, try pairing again"
    );

    // Stale repeated fault frame on CarPlayStandby must NOT re-trigger expired notices.
    for i in 0..300 {
        h.engine.step(1.0 / 60.0, 1.0 + f64::from(i) / 60.0);
    }
    assert!(h.engine.frame().status_notice.is_empty());
    h.bt_event(false, 0, &[], busy, 6_500, 6_500);
    assert!(h.engine.frame().status_notice.is_empty());
    assert!(h.engine.frame().pairing.session.is_expired());

    // 2. Active SSP passkey modal is dismissed cleanly on pairing failure (even without a prior
    //    BtSspCleared) so a stale passkey dialog can never linger after BlueZ aborts pairing.
    let mut h2 = BtHarness::new();
    h2.start_pairing(1_000);
    h2.subsys.on_set_pairing_mode(true);
    h2.bt_event(true, 120, &[], None, 1_100, 1_100);
    apply_bt_ssp_to_kodo(&mut h2.engine, "Phone A", 123_456, 1.2);
    assert!(matches!(
        h2.engine.frame().confirm.active,
        Some(ConfirmKind::SspPasskey {
            passkey: 123_456,
            ..
        })
    ));

    h2.bt_event(false, 0, &[], busy, 1_300, 1_300);
    assert_eq!(
        h2.engine.frame().confirm.active,
        None,
        "on_bt_pairing_failed must dismiss any active SSP passkey modal"
    );
}

#[test]
fn persistent_bt_hw_fault_surfaces_loudly_shields_live_carplay_and_preserves_external_faults() {
    let mut h = BtHarness::new();
    let phone = make_bt_device("02:00:00:00:00:17", "Driver iPhone", false, false);
    let devs = [phone];

    // 1. Genuine persistent hardware fault (`bt_ready == false`) surfaces loudly on Home and
    //    clears immediately once BlueZ recovers (`bt_ready == true && fault == None`).
    h.bt_event_raw(
        BtEventInput {
            adapter_name: "Mazda Greenlight",
            discoverable: false,
            remaining_s: 0,
            bt_ready: false,
            carplay_live: false,
            devices: &devs,
            fault: Some("Bluetooth adapter (hci0) unavailable"),
        },
        100,
        100,
    );
    assert_eq!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert_eq!(
        h.engine.frame().carplay.fault_reason.as_str(),
        "Bluetooth adapter (hci0) unavailable"
    );

    h.bt_event(false, 0, &devs, None, 200, 200);
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert!(h.engine.frame().carplay.fault_reason.is_empty());

    // 2. While CarPlay IS live, a `!bt_ready` hardware fault MUST NOT clobber active CarPlay,
    //    and surfaces on Home immediately if CarPlay disconnects before BlueZ recovers!
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    h.connect_session("Driver iPhone", 1_000);
    h.pairing.sync_carplay_live(true, &mut h.engine, 1.0);
    assert_eq!(
        h.engine.frame().carplay.status,
        CarPlayLinkStatus::Connected
    );

    h.bt_event_raw(
        BtEventInput {
            adapter_name: "Mazda Greenlight",
            discoverable: false,
            remaining_s: 0,
            bt_ready: false,
            carplay_live: true,
            devices: &devs,
            fault: Some("Bluetooth D-Bus service unavailable"),
        },
        1_200,
        1_200,
    );
    assert_eq!(
        h.engine.frame().carplay.status,
        CarPlayLinkStatus::Connected
    );
    assert!(h.engine.frame().carplay.fault_reason.is_empty());

    // CarPlay disconnects while BlueZ is still down -> persistent HW fault surfaces loudly!
    h.subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: h.next_session_id.saturating_sub(1),
        },
        1_500,
        &mut h.engine,
        1.5,
    );
    h.pairing.sync_carplay_live(false, &mut h.engine, 1.5);
    assert_eq!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert_eq!(
        h.engine.frame().carplay.fault_reason.as_str(),
        "Bluetooth D-Bus service unavailable"
    );

    // HAL disconnect clears Bluetooth-owned persistent fault cleanly.
    h.pairing.reset_on_hal_disconnect(&mut h.engine, 1.8);
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert!(h.engine.frame().carplay.fault_reason.is_empty());

    // 3. Hydrated-cache early-return path follows the exact same persistent vs transient rules
    //    for both real mzdd wire (`bt_ready == false`) and forward-compatible (`bt_ready == true`).
    h.pairing.reconcile_hydrated_cache_fault(
        false,
        Some("dbus error org.bluez.Error.Busy: "),
        false,
        &mut h.engine,
        2.0,
    );
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    h.pairing.reconcile_hydrated_cache_fault(
        true,
        Some("dbus error org.bluez.Error.Busy: "),
        false,
        &mut h.engine,
        2.05,
    );
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    h.pairing.reconcile_hydrated_cache_fault(
        false,
        Some("Bluetooth adapter (hci0) unavailable"),
        false,
        &mut h.engine,
        2.1,
    );
    assert_eq!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    h.pairing
        .reconcile_hydrated_cache_fault(true, None, false, &mut h.engine, 2.2);
    assert_ne!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);

    // 4. Non-BT `CarPlayFault` (e.g. MFi / Wi-Fi) MUST NOT be clobbered by healthy BT snapshots!
    h.engine.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc("MFi Auth Chip Fault"))),
        3.0,
    );
    assert_eq!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    h.bt_event(false, 0, &devs, None, 3_100, 3_100);
    assert_eq!(h.engine.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert_eq!(
        h.engine.frame().carplay.fault_reason.as_str(),
        "MFi Auth Chip Fault"
    );
}

#[test]
fn carplay_video_state_promotes_cached_primary_when_bt_mac_enriches_mid_session() {
    let dir = std::env::temp_dir().join(format!(
        "greenlight-mid-session-mac-promote-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut storage = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    storage.sync_cached_paired_devices(&[
        CachedPairedDevice {
            name: "iPhone".to_string(),
            address: "58:E2:00:00:00:01".to_string(),
        },
        CachedPairedDevice {
            name: "iPhone".to_string(),
            address: "E4:53:41:B8:C2:05".to_string(),
        },
    ]);
    let bt_devices = [
        make_bt_device("58:E2:00:00:00:01", "iPhone", false, false),
        make_bt_device("E4:53:41:B8:C2:05", "iPhone", false, false),
    ];
    let eng = KodoEngine::new_live();
    let mut state = CarPlayVideoState::default();

    // Tick 1: SessionState #1 connects with bt_mac=None; ambiguous duplicate name leaves slot 0
    // on 58:E2:... until disableBluetooth verifies the peer MAC.
    let edge1 = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: false,
        transport: &ActiveCarPlayTransport::Wireless { bt_mac: None },
        bt_devices: &bt_devices,
        active_connect_mac: None,
        last_carplay_device: Some("iPhone"),
        engine: &eng,
        storage: &mut storage,
    });
    assert!(edge1.became_live);
    assert_eq!(edge1.active_mac_update, ActiveMacUpdate::Unchanged);
    assert_eq!(
        storage.settings().cached_paired_devices[0].address,
        "58:E2:00:00:00:01"
    );

    // Tick 2: SessionState #2 enriches verified bt_mac=E4:53:41:B8:C2:05 while live -> promotes
    // slot 1 to cached_paired_devices[0] and signals ActiveMacUpdate::Set!
    let enriched = ActiveCarPlayTransport::Wireless {
        bt_mac: Some("E4:53:41:B8:C2:05".to_string()),
    };
    let edge2 = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: false,
        transport: &enriched,
        bt_devices: &bt_devices,
        active_connect_mac: None,
        last_carplay_device: Some("iPhone"),
        engine: &eng,
        storage: &mut storage,
    });
    assert!(!edge2.became_live);
    assert!(!edge2.became_inactive);
    assert_eq!(
        edge2.active_mac_update,
        ActiveMacUpdate::Set("E4:53:41:B8:C2:05".to_string())
    );
    assert_eq!(
        storage.settings().cached_paired_devices[0].address,
        "E4:53:41:B8:C2:05"
    );

    // Tick 3: Steady-state repeat with same verified MAC is strictly idempotent.
    let edge3 = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: true,
        transport: &enriched,
        bt_devices: &bt_devices,
        active_connect_mac: None,
        last_carplay_device: Some("iPhone"),
        engine: &eng,
        storage: &mut storage,
    });
    assert_eq!(edge3.active_mac_update, ActiveMacUpdate::Unchanged);

    // Tick 4: Hot-switch to Wired USB clears tracked active wireless MAC without clobbering cache.
    let edge4 = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: true,
        transport: &ActiveCarPlayTransport::WiredUsb,
        bt_devices: &bt_devices,
        active_connect_mac: None,
        last_carplay_device: Some("iPhone"),
        engine: &eng,
        storage: &mut storage,
    });
    assert_eq!(edge4.active_mac_update, ActiveMacUpdate::Clear);
    assert_eq!(
        storage.settings().cached_paired_devices[0].address,
        "E4:53:41:B8:C2:05"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn carplay_video_state_handles_live_wireless_none_switches_and_active_connect_mac() {
    let dir = std::env::temp_dir().join(format!(
        "greenlight-mid-session-mac-switch-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut storage = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    storage.sync_cached_paired_devices(&[
        CachedPairedDevice {
            name: "iPhone".to_string(),
            address: "E4:53:41:B8:C2:05".to_string(),
        },
        CachedPairedDevice {
            name: "iPhone".to_string(),
            address: "58:E2:00:00:00:01".to_string(),
        },
    ]);
    let bt_devices = [
        make_bt_device("58:E2:00:00:00:01", "iPhone", false, false),
        make_bt_device("E4:53:41:B8:C2:05", "iPhone", false, false),
    ];
    let mut eng_mut = KodoEngine::new_live();
    eng_mut.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone", false, false),
            PairedDeviceUi::new("iPhone", false, false),
        ],
        &[
            StackStr::from_str_trunc("58:E2:00:00:00:01"),
            StackStr::from_str_trunc("E4:53:41:B8:C2:05"),
        ],
    );
    eng_mut.handle_input(KodoInput::CarPlayConnected(true), 1.0);
    let mut state = CarPlayVideoState::default();
    let _ = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: true,
        transport: &ActiveCarPlayTransport::WiredUsb,
        bt_devices: &bt_devices,
        active_connect_mac: None,
        last_carplay_device: Some("iPhone"),
        engine: &eng_mut,
        storage: &mut storage,
    });

    // 1. Live switch WiredUsb -> Wireless { bt_mac: None } resolves target phone via
    //    active_connect_mac, promotes cached slot 0, and clears active_connect_mac via bt sync.
    let mut last_active_mac: Option<String> = None;
    let mut active_connect_mac: Option<String> = Some("58:E2:00:00:00:01".to_string());
    let wireless_none = ActiveCarPlayTransport::Wireless { bt_mac: None };
    let edge1 = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: true,
        transport: &wireless_none,
        bt_devices: &bt_devices,
        active_connect_mac: active_connect_mac.as_deref(),
        last_carplay_device: Some("iPhone"),
        engine: &eng_mut,
        storage: &mut storage,
    });
    assert_eq!(
        edge1.active_mac_update,
        ActiveMacUpdate::Set("58:E2:00:00:00:01".to_string())
    );
    assert_eq!(
        storage.settings().cached_paired_devices[0].address,
        "58:E2:00:00:00:01"
    );
    apply_session_edge_to_bt_state(
        edge1,
        &wireless_none,
        false,
        &mut last_active_mac,
        &mut active_connect_mac,
        &mut eng_mut,
    );
    assert_eq!(last_active_mac.as_deref(), Some("58:E2:00:00:00:01"));
    assert_eq!(active_connect_mac, None);
    assert!(eng_mut.is_device_carplay_connected(0));

    // 2. Enrich to 58:E2:..., then live disconnect-free switch to an unknown wireless phone
    //    (Wireless { bt_mac: None }, not in bt_devices) MUST exclude 58:E2:... and emit Clear
    //    instead of leaving last_active_carplay_mac stale on 58:E2:...
    let wireless_a = ActiveCarPlayTransport::Wireless {
        bt_mac: Some("58:E2:00:00:00:01".to_string()),
    };
    let edge2a = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: true,
        transport: &wireless_a,
        bt_devices: &bt_devices,
        active_connect_mac: None,
        last_carplay_device: Some("iPhone"),
        engine: &eng_mut,
        storage: &mut storage,
    });
    assert_eq!(
        edge2a.active_mac_update,
        ActiveMacUpdate::Set("58:E2:00:00:00:01".to_string())
    );
    let single_bt = [make_bt_device("58:E2:00:00:00:01", "iPhone", false, false)];
    let edge2b = state.sync_session_edge(SessionEdgeSyncInputs {
        carplay_live: true,
        dmabuf_live: true,
        transport: &wireless_none,
        bt_devices: &single_bt,
        active_connect_mac: None,
        last_carplay_device: Some("Guest iPhone"),
        engine: &eng_mut,
        storage: &mut storage,
    });
    assert_eq!(edge2b.active_mac_update, ActiveMacUpdate::Clear);
    apply_session_edge_to_bt_state(
        edge2b,
        &wireless_none,
        false,
        &mut last_active_mac,
        &mut active_connect_mac,
        &mut eng_mut,
    );
    assert_eq!(last_active_mac, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn apply_session_edge_to_bt_state_preserves_or_clears_active_connect_mac() {
    let mut eng = KodoEngine::new_live();
    let wireless_a = ActiveCarPlayTransport::Wireless {
        bt_mac: Some("58:E2:00:00:00:01".to_string()),
    };
    let wireless_b = ActiveCarPlayTransport::Wireless {
        bt_mac: Some("E4:53:41:B8:C2:05".to_string()),
    };
    let mut last_active_mac: Option<String> = None;
    let mut active_connect_mac: Option<String> = Some("E4:53:41:B8:C2:05".to_string());

    // Backgrounded wrong-phone MAC enrichment preserves pending active_connect_mac for target.
    apply_session_edge_to_bt_state(
        crate::supervisor::video::carplay::CarPlaySessionEdge {
            active_mac_update: ActiveMacUpdate::Set("58:E2:00:00:00:01".to_string()),
            ..Default::default()
        },
        &wireless_a,
        true,
        &mut last_active_mac,
        &mut active_connect_mac,
        &mut eng,
    );
    assert_eq!(last_active_mac.as_deref(), Some("58:E2:00:00:00:01"));
    assert_eq!(active_connect_mac.as_deref(), Some("E4:53:41:B8:C2:05"));

    // Matching target-phone MAC enrichment clears active_connect_mac cleanly.
    apply_session_edge_to_bt_state(
        crate::supervisor::video::carplay::CarPlaySessionEdge {
            active_mac_update: ActiveMacUpdate::Set("E4:53:41:B8:C2:05".to_string()),
            ..Default::default()
        },
        &wireless_b,
        true,
        &mut last_active_mac,
        &mut active_connect_mac,
        &mut eng,
    );
    assert_eq!(last_active_mac.as_deref(), Some("E4:53:41:B8:C2:05"));
    assert_eq!(active_connect_mac, None);
}

#[test]
fn ap_companion_guard_suppresses_evict_wifi_sta_strictly_while_active() {
    use crate::supervisor::kodo_actions::should_suppress_hal_cmd_for_ap_companion;

    let evict_one = HalCommand::EvictWifiSta {
        ipv4: [192, 168, 100, 105],
    };
    let evict_all = HalCommand::EvictWifiSta { ipv4: [0, 0, 0, 0] };
    let coex = HalCommand::SetRadioCoex {
        wifi_priority: true,
    };

    assert!(should_suppress_hal_cmd_for_ap_companion(true, &evict_one));
    assert!(should_suppress_hal_cmd_for_ap_companion(true, &evict_all));
    assert!(!should_suppress_hal_cmd_for_ap_companion(true, &coex));
    assert!(!should_suppress_hal_cmd_for_ap_companion(false, &evict_one));
    assert!(!should_suppress_hal_cmd_for_ap_companion(false, &evict_all));
}
