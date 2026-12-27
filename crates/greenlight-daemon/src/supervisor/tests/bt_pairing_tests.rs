// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for Bluetooth pairing synchronization, cached paired-device boot hydration,
//! hot-swap MAC resolution, coex protection, and SSP confirmation across Reverse.

use super::{make_bt_device, make_clock};
use crate::guest_storage::{CachedPairedDevice, GuestSettings};
use crate::pairing::{apply_bt_event_to_kodo, apply_bt_ssp_to_kodo};
use crate::subsystems::GuestSubsystems;
use crate::supervisor::bt_pairing::{
    BootBtCacheState, BtEventInput, BtPairEventOutcome, BtPairingSync, bt_devices_to_cached,
    connected_bt_mac, is_forgetting_last_bt_device, pairing_has_new_device,
    resolve_active_carplay_bt_mac, snapshot_bt_devices,
};
use crate::supervisor::settings_maint::hydrate_kodo_and_subsys_from_settings;
use greenlight_carplay::{ButtonRouterConfig, ContinuityCommand, ContinuityEvent};
use greenlight_kodo::state::{
    CarPlayLinkStatus, ConfirmKind, HardKey, KodoAction, KodoEngine, KodoInput, PairedDeviceUi,
    Screen, WarningId,
};
use mzd_protocol::{
    BluetoothDevice, HalCommand, VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0157,
};
use std::time::{Duration, Instant};

struct BtHarness {
    engine: KodoEngine,
    subsys: GuestSubsystems,
    pairing: BtPairingSync,
    t0: Instant,
}

impl BtHarness {
    fn new() -> Self {
        Self {
            engine: KodoEngine::new_live(),
            subsys: GuestSubsystems::new(ButtonRouterConfig::default(), None),
            pairing: BtPairingSync::default(),
            t0: Instant::now(),
        }
    }

    fn bt_event(
        &mut self,
        discoverable: bool,
        remaining_s: u16,
        devices: &[BluetoothDevice],
        fault: Option<&str>,
        offset_ms: u64,
        now_ms: u64,
    ) -> BtPairEventOutcome {
        self.pairing.on_bt_event(
            BtEventInput {
                adapter_name: "Mazda Greenlight",
                discoverable,
                remaining_s,
                devices,
                fault,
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

    fn connect_session(&mut self, name: &str, now_ms: u64) {
        self.subsys.on_continuity_event(
            ContinuityEvent::SessionState {
                connected: true,
                device_name: Some(name.into()),
                wireless: true,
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
fn v1_silicon_p1_pairing_baseline_detects_only_new_bt_device() {
    let existing = vec![make_bt_device(
        "aa:bb:cc:dd:ee:01",
        "Bench iPhone",
        true,
        false,
    )];
    let baseline = snapshot_bt_devices(&existing);
    assert_eq!(
        connected_bt_mac(&existing),
        Some("aa:bb:cc:dd:ee:01".into())
    );

    let bouncing = vec![make_bt_device(
        "AA:BB:CC:DD:EE:01",
        "Bench iPhone",
        true,
        false,
    )];
    assert!(!pairing_has_new_device(&baseline, &bouncing));

    let with_new = vec![
        bouncing[0].clone(),
        make_bt_device("11:22:33:44:55:66", "Passenger iPhone", false, false),
    ];
    assert!(pairing_has_new_device(&baseline, &with_new));
}

fn open_pairing_from_device_horizon(
    h: &mut BtHarness,
    initial_phones: &[BluetoothDevice],
    phone_a_addr: &str,
) {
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
    assert!(h.engine.frame().pairing_horizon_open);
    assert!(h.engine.frame().pairing_active);
    let _ = h.engine.drain_actions().count();

    h.pairing.on_start_pairing(initial_phones, h.t0);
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
        "Mazda Greenlight",
        false,
        0,
        false,
        &initial_phones,
        None,
        0.5,
    );
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), 0.45);
    h.connect_session("Driver iPhone", 500);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);

    open_pairing_from_device_horizon(&mut h, &initial_phones, &phone_a.address);

    assert!(
        !h.bt_event(true, 118, &initial_phones, None, 200, 1_500)
            .new_phone_paired
    );
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.engine.frame().pairing_active);
    assert!(h.engine.frame().pairing_horizon_open);

    h.connect_session("Driver iPhone", 2_000);
    h.radio_priority(true, 2_010);
    assert!(h.subsys.is_bt_pairing_active());
    assert!(h.subsys.outbox_hal.is_empty());
    assert!(h.engine.frame().pairing_active);
    assert!(h.engine.frame().pairing_horizon_open);
    h.subsys.outbox_continuity.clear();

    let all_phones = vec![phone_a, phone_prev, phone_b.clone()];
    let paired_out = h.bt_event(true, 95, &all_phones, None, 3_050, 3_050);
    assert!(paired_out.new_phone_paired);
    assert_eq!(
        paired_out.paired_mac.as_deref(),
        Some(phone_b.address.as_str())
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
    assert!(!h.engine.frame().pairing_active);
    assert!(!h.engine.frame().pairing_horizon_open);
    assert!(!h.engine.frame().device_horizon_open);
    assert_eq!(h.engine.frame().screen, Screen::Home);

    verify_post_bond_coex_shield_and_handoff(&mut h, &all_phones);
}

fn verify_post_bond_coex_shield_and_handoff(h: &mut BtHarness, all_phones: &[BluetoothDevice]) {
    assert!(
        !h.bt_event(true, 94, all_phones, None, 3_100, 3_100)
            .new_phone_paired
    );
    assert!(!h.engine.frame().pairing_active);
    assert!(!h.engine.frame().pairing_horizon_open);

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

    h.pairing.on_start_pairing(&[], h.t0);
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(true, 120, &[], None, 100, 100);
    assert!(h.engine.frame().pairing_active);
    assert!(!h.engine.frame().pairing_expired);

    h.pairing
        .on_cancel_pairing(false, h.t0 + Duration::from_millis(500));
    h.subsys.on_set_pairing_mode(false);
    h.bt_event(false, 0, &[], None, 600, 600);
    assert!(!h.engine.frame().pairing_active);
    assert!(!h.engine.frame().pairing_expired);

    h.pairing
        .on_start_pairing(&[], h.t0 + Duration::from_secs(2));
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(true, 120, &[], None, 2_100, 2_100);
    h.bt_event(false, 0, &[], None, 122_000, 122_000);
    assert!(!h.engine.frame().pairing_active);
    assert!(h.engine.frame().pairing_expired);

    h.bt_event(false, 0, &[], None, 123_000, 123_000);
    assert!(h.engine.frame().pairing_expired);

    h.pairing
        .on_start_pairing(&[], h.t0 + Duration::from_secs(130));
    h.subsys.on_set_pairing_mode(true);
    h.engine
        .set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    h.pairing
        .on_cancel_pairing(true, h.t0 + Duration::from_secs(250));
    h.subsys.on_set_pairing_mode(false);
    h.bt_event(false, 0, &[], None, 251_000, 251_000);
    assert!(!h.engine.frame().pairing_active);
    assert!(h.engine.frame().pairing_expired);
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

    h.pairing.on_start_pairing(&existing, h.t0);
    h.subsys.on_set_pairing_mode(true);
    assert!(
        !h.bt_event(false, 0, &existing, None, 3_000, 3_000)
            .new_phone_paired
    );
    assert!(h.engine.frame().pairing_active);

    assert!(
        !h.bt_event(true, 120, &dropped, None, 3_200, 3_200)
            .new_phone_paired
    );
    assert!(h.engine.frame().pairing_active);

    h.radio_priority(true, 3_300);
    h.subsys.outbox_hal.clear();
    h.subsys.outbox_continuity.clear();

    h.pairing.on_ssp_accepted("02:00:00:00:00:aa");
    let outcome = h.bt_event(true, 95, &repaired, None, 5_000, 5_000);
    assert!(outcome.new_phone_paired);
    assert!(!h.engine.frame().pairing_active);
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

    h.pairing
        .on_start_pairing(&dropped, h.t0 + Duration::from_secs(10));
    h.subsys.on_set_pairing_mode(true);
    h.bt_event(
        false,
        0,
        &dropped,
        Some("Bluetooth adapter unavailable"),
        10_200,
        10_200,
    );
    assert!(!h.engine.frame().pairing_active);
    assert!(!h.subsys.is_bt_pairing_active());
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

    h.pairing
        .on_start_pairing(std::slice::from_ref(&phone_a), h.t0);
    h.subsys.on_set_pairing_mode(true);
    h.subsys
        .on_disconnect_carplay_session(active_mac, false, true, 40_470, &mut h.engine, 40.47);
    h.subsys.push_hal(HalCommand::BtStartPairing);
    h.subsys.outbox_hal.clear();
    h.subsys.outbox_continuity.clear();

    assert!(
        !h.bt_event(true, 120, std::slice::from_ref(&phone_a), None, 200, 40_670)
            .new_phone_paired
    );

    let both_phones = vec![phone_a, phone_b_se];
    let out = h.bt_event(true, 111, &both_phones, None, 8_398, 48_868);
    assert!(out.new_phone_paired);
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
    assert_eq!(h.engine.frame().carplay_device_name.as_str(), "iPhone");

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

fn verify_boot_bt_cache_edge_cases() {
    let mut instant_wipe = BootBtCacheState::new(true);
    assert!(!instant_wipe.should_preserve_cached_on_bt_event(
        &[],
        false,
        true,
        None,
        Duration::ZERO,
        false,
    ));
    assert!(instant_wipe.should_sync_disk_cache(true, None, &[]));

    let mut deferred_wipe = BootBtCacheState::new(true);
    assert!(deferred_wipe.should_preserve_cached_on_bt_event(
        &[],
        false,
        true,
        None,
        Duration::from_millis(500),
        true,
    ));
    assert!(!deferred_wipe.should_expire_grace(Duration::from_secs(2), true));
    assert!(deferred_wipe.should_expire_grace(Duration::from_secs(2), false));
    assert!(!deferred_wipe.should_expire_grace(Duration::from_secs(3), false));

    let mut uninit = BootBtCacheState::new(true);
    assert!(!uninit.should_expire_grace(Duration::from_secs(12), false));

    let mut faulted = BootBtCacheState::new(true);
    assert!(faulted.should_preserve_cached_on_bt_event(
        &[],
        false,
        false,
        None,
        Duration::from_secs(2),
        false,
    ));
    assert!(faulted.should_preserve_cached_on_bt_event(
        &[],
        false,
        false,
        Some("Bluetooth initializing"),
        Duration::from_secs(3),
        false,
    ));
    assert!(!faulted.should_expire_grace(Duration::from_secs(10), false));

    let mut wiped = BootBtCacheState::new(true);
    assert!(wiped.should_preserve_cached_on_bt_event(
        &[],
        false,
        false,
        None,
        Duration::from_secs(2),
        false,
    ));
    assert!(!wiped.should_expire_grace(Duration::from_secs(9), true));
    assert!(wiped.should_expire_grace(Duration::from_secs(8), false));
    assert!(!wiped.should_expire_grace(Duration::from_secs(9), false));
    assert!(wiped.should_sync_disk_cache(false, None, &[]));

    let mut mutated = BootBtCacheState::new(true);
    mutated.on_user_mutation();
    assert!(!mutated.should_preserve_cached_on_bt_event(
        &[],
        false,
        false,
        None,
        Duration::from_secs(1),
        false,
    ));
}

#[test]
fn wave20c_boot_cached_paired_phone_hydrates_frame0_and_reconciles_bluez() {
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
        engine.frame().carplay_device_name.as_str(),
        "Alexander's iPhone"
    );
    assert_eq!(engine.frame().carplay_status, CarPlayLinkStatus::Connecting);

    let mut cache_state = BootBtCacheState::new(true);
    assert!(cache_state.should_preserve_cached_on_bt_event(
        &[],
        false,
        false,
        None,
        Duration::from_millis(1_850),
        false,
    ));
    assert!(cache_state.should_preserve_cached_on_bt_event(
        &[],
        false,
        false,
        Some("Bluetooth initializing"),
        Duration::from_secs(10),
        false,
    ));
    assert!(cache_state.should_preserve_cached_on_bt_event(
        &[],
        false,
        true,
        Some("BlueZ adapter fault"),
        Duration::from_secs(10),
        false,
    ));
    assert!(!cache_state.should_expire_grace(Duration::from_secs(4), false));

    let live_devs = vec![
        make_bt_device("02:00:00:00:00:BB", "Passenger iPhone", false, false),
        make_bt_device("02:00:00:00:00:aa", "Alexander's iPhone", true, false),
    ];
    assert!(!cache_state.should_preserve_cached_on_bt_event(
        &live_devs,
        false,
        true,
        None,
        Duration::from_millis(4_420),
        false,
    ));
    assert!(cache_state.should_sync_disk_cache(true, None, &live_devs));
    let cached_out = bt_devices_to_cached(&live_devs, None, None);
    assert_eq!(cached_out.len(), 2);
    assert_eq!(cached_out[0].name, "Alexander's iPhone");
    assert_eq!(cached_out[0].address, "02:00:00:00:00:AA");

    assert!(!cache_state.should_preserve_cached_on_bt_event(
        &[],
        false,
        false,
        None,
        Duration::from_secs(5),
        false,
    ));
    assert!(!cache_state.should_sync_disk_cache(false, None, &[]));
    assert!(cache_state.should_sync_disk_cache(true, None, &[]));
    assert!(!cache_state.should_sync_disk_cache(true, Some("fault"), &[]));

    verify_boot_bt_cache_edge_cases();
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
        engine.frame().confirm_active,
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
        engine.frame().confirm_active,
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
