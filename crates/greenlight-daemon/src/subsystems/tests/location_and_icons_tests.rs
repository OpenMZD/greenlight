// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for OEM Return icon materialization/security and Layer-1 GNSS -> CarPlay NMEA
//! location streaming.

use crate::subsystems::oem_icons::EMBEDDED_OEM_ICONS;
use crate::subsystems::*;
use greenlight_carplay::{
    ButtonRouterConfig, ContinuityCommand, ContinuityEvent,
    GnssFixQuality as CarPlayGnssFixQuality, NmeaSentenceMask, verify_nmea_sentence,
};
use greenlight_kodo::state::KodoEngine;
use mzd_protocol::{GnssFixObservation, GnssFixQuality as MzdGnssFixQuality, HalCommand};
use std::fs;

#[test]
fn walkup3_oem_icons_fallback_atomic_0644_nofollow_and_immediate_connect_push() {
    let base =
        std::env::temp_dir().join(format!("gl-walkup3-oem-icons-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();

    // 1. Missing disk paths -> materializes embedded 120/180/256 PNGs atomically with 0755/0644!
    let missing = base.join("does-not-exist");
    let fallback = base.join("greenlight-oem-icons");
    let (set, dir, source) =
        load_oem_icons_with_search(None, &[missing.as_path()], &fallback).unwrap();
    assert_eq!(source, "embedded");
    assert_eq!(dir, fallback);
    assert_eq!(set.get(120).unwrap().width_px, 120);
    assert_eq!(set.get(180).unwrap().width_px, 180);
    assert_eq!(set.get(256).unwrap().width_px, 256);
    let embedded_total: usize = EMBEDDED_OEM_ICONS.iter().map(|(_, b)| b.len()).sum();
    assert!(
        embedded_total <= greenlight_carplay::MAX_OEM_ICON_TOTAL_IW10_BYTES,
        "embedded OEM PNG total ({embedded_total} B) must stay <= {} B IPv6+HAP IW10 ceiling",
        greenlight_carplay::MAX_OEM_ICON_TOTAL_IW10_BYTES
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&fallback).unwrap().permissions().mode() & 0o777,
            0o755
        );
        for fname in [
            "carplay-mazda-oem-120.png",
            "carplay-mazda-oem-180.png",
            "carplay-mazda-oem-256.png",
        ] {
            let p = fallback.join(fname);
            assert_eq!(
                fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
    }

    // 2. Symlink refusal (`O_NOFOLLOW` / symlink_metadata): refuses symlink dir AND symlink file!
    #[cfg(unix)]
    {
        let real_dir = base.join("real-target");
        fs::create_dir_all(&real_dir).unwrap();
        let sym_dir = base.join("sym-dir");
        std::os::unix::fs::symlink(&real_dir, &sym_dir).unwrap();
        assert!(
            materialize_embedded_oem_icons(&sym_dir).is_err(),
            "must refuse symlink oem icon directory"
        );

        let file_sym_dir = base.join("file-sym-dir");
        fs::create_dir_all(&file_sym_dir).unwrap();
        std::os::unix::fs::symlink(
            fallback.join("carplay-mazda-oem-120.png"),
            file_sym_dir.join("carplay-mazda-oem-120.png"),
        )
        .unwrap();
        assert!(
            materialize_embedded_oem_icons(&file_sym_dir).is_err(),
            "must refuse symlink oem icon file"
        );
    }

    // 3. Explicit env dir overrides disk & embedded cleanly!
    let (env_set, env_dir, env_src) =
        load_oem_icons_with_search(Some(&fallback), &[missing.as_path()], &base.join("unused"))
            .unwrap();
    assert_eq!(env_src, "env");
    assert_eq!(env_dir, fallback);
    assert_eq!(env_set.icons.len(), 3);

    // 4. `on_continuity_connected()` pushes `SetOemIcons` IMMEDIATELY before any Hello/SessionState!
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), Some(set.clone()));
    subsys.on_continuity_connected(0, &mut eng, 0.0);
    let cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            ContinuityCommand::SetOemIcons { icons, .. }
                if icons.len() == 3 && icons.iter().all(|i| i.path.is_some())
        )),
        "on_continuity_connected() must immediately push SetOemIcons with on-disk paths: {cmds:?}"
    );

    // 4. Deferred `set_oem_icons` after `on_continuity_connected` pushes `SetOemIcons` immediately!
    let mut deferred = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    deferred.on_continuity_connected(0, &mut eng, 0.0);
    assert!(
        !deferred
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetOemIcons { .. })),
        "before background OEM icon load completes, no SetOemIcons is queued yet"
    );
    deferred.set_oem_icons(Some(set.clone()));
    assert!(
        deferred
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetOemIcons { icons, .. } if icons.len() == 3)),
        "set_oem_icons after continuity connect must immediately enqueue SetOemIcons"
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn walkup3_connect_session_cancel_and_two_phone_hot_swap_fifo_order() {
    let mut eng = KodoEngine::new_live();
    let mut deferred = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    deferred.on_continuity_connected(0, &mut eng, 0.0);
    deferred.outbox_continuity.clear();
    deferred.outbox_hal.clear();
    deferred.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("02:00:00:00:00:01".into()),
            target_device_name: Some("Phone A".into()),
            active_bt_mac_to_preempt: None,
            force_local_teardown: false,
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert_eq!(
        deferred.outbox_continuity.pop_front(),
        Some(ContinuityCommand::ConnectSession {
            bt_mac: Some("02:00:00:00:00:01".into()),
        })
    );
    assert!(
        deferred.outbox_hal.is_empty(),
        "ConnectPairedDevice must route through cprxd ConnectSession, not race mzdd BtConnect"
    );

    deferred.on_cancel_carplay_connect_session(Some("02:00:00:00:00:01".into()), false);
    assert_eq!(
        deferred.outbox_continuity.pop_front(),
        Some(ContinuityCommand::DisconnectSession {
            clear_bt_last: false,
            bt_mac: Some("02:00:00:00:00:01".into()),
        })
    );
    assert!(
        !deferred
            .outbox_hal
            .iter()
            .any(|c| matches!(c, HalCommand::BtCancelPairing)),
        "CancelBtConnect must never emit BtCancelPairing"
    );

    // 2-phone hot-swap while Phone A is live MUST emit DisconnectSession STRICTLY
    // BEFORE ConnectSession { bt_mac: Some(MAC_B) } in FIFO order, and preserve Phone B's
    // explicit_connect focus + Kodo connecting state!
    eng.set_paired_devices(&[
        greenlight_kodo::state::PairedDeviceUi::new("Phone A", true, false),
        greenlight_kodo::state::PairedDeviceUi::new("Phone B", false, false),
    ]);
    deferred.on_carplay_connected(true, 2_000, &mut eng, 2.0);
    assert!(deferred.modes.carplay_connected());
    deferred.outbox_continuity.clear();
    deferred.on_cancel_carplay_connect_session(Some("02:00:00:00:00:02".into()), true);
    assert!(
        deferred.outbox_continuity.is_empty(),
        "CancelBtConnect while live CarPlay is active must never send DisconnectSession"
    );
    assert!(deferred.modes.carplay_connected());

    eng.set_paired_devices(&[
        greenlight_kodo::state::PairedDeviceUi::new("Phone A", true, false),
        greenlight_kodo::state::PairedDeviceUi::new("Phone B", false, true),
    ]);
    deferred.outbox_continuity.clear();
    deferred.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("02:00:00:00:00:02".into()),
            target_device_name: Some("Phone B".into()),
            active_bt_mac_to_preempt: Some("02:00:00:00:00:01".into()),
            force_local_teardown: true,
        },
        2_500,
        &mut eng,
        2.5,
    );
    let fifo: Vec<_> = deferred.outbox_continuity.drain(..).collect();
    assert_eq!(
        fifo,
        vec![
            ContinuityCommand::DisconnectSession {
                clear_bt_last: false,
                bt_mac: Some("02:00:00:00:00:01".into()),
            },
            ContinuityCommand::ConnectSession {
                bt_mac: Some("02:00:00:00:00:02".into()),
            },
        ],
        "2-phone hot-swap must send DisconnectSession strictly before ConnectSession"
    );
    assert!(
        matches!(
            deferred.carplay_focus(),
            CarPlayFocus::Disconnected {
                user_backgrounded: false,
                explicit_connect: true,
                ..
            }
        ),
        "2-phone hot-swap must leave explicit_connect=true and user_backgrounded=false"
    );
    assert!(
        eng.is_device_carplay_connecting(1),
        "2-phone hot-swap teardown must preserve Phone B connecting state in Kodo"
    );
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Phone B",
        "2-phone hot-swap teardown must surface Phone B as active connecting target on Home"
    );
}

fn sample_valid_gnss_obs() -> GnssFixObservation {
    GnssFixObservation {
        observed_mono_ms: 42_500,
        utc_ms: Some(1_775_845_797_000),
        fix_quality: MzdGnssFixQuality::Gps,
        satellites: 9,
        lat_e7: Some(430_730_510),
        lon_e7: Some(-894_012_300),
        alt_mm: Some(265_400),
        geoid_sep_mm: Some(-34_200),
        speed_cm_s: Some(1_250), // 12.5 m/s = 45.0 km/h
        heading_mdeg: Some(180_250),
        hdop_e2: Some(95),
        nmea_sentences: vec![
            greenlight_carplay::format_nmea_sentence(
                "GPGGA,182957.00,4304.3831,N,08924.0738,W,1,09,0.95,265.4,M,-34.2,M,,",
            )
            .trim_end()
            .to_owned(),
            greenlight_carplay::format_nmea_sentence(
                "GPRMC,182957.00,A,4304.3831,N,08924.0738,W,24.30,180.25,100426,,,A",
            )
            .trim_end()
            .to_owned(),
            greenlight_carplay::format_nmea_sentence("GPVTG,180.25,T,,M,24.30,N,45.00,K,A")
                .trim_end()
                .to_owned(),
        ],
    }
}

#[test]
fn wave11b_gnss_fix_forwards_to_carplay_only_when_valid_and_streaming() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let valid_obs = sample_valid_gnss_obs();

    subsys.on_continuity_event(
        ContinuityEvent::LocationControl {
            active: true,
            mask: NmeaSentenceMask::iap2_standard(),
        },
        1_000,
        &mut eng,
        1.0,
    );
    let invalid_obs = GnssFixObservation::default();
    assert_eq!(
        subsys.on_gnss_fix(&invalid_obs, 1_100),
        GnssMapsAction::None
    );
    assert!(
        subsys.outbox_continuity.is_empty(),
        "invalid indoor GNSS fix (fix_quality == 0) must never emit SendLocation"
    );

    subsys.on_continuity_event(
        ContinuityEvent::LocationControl {
            active: false,
            mask: NmeaSentenceMask::iap2_standard(),
        },
        1_200,
        &mut eng,
        1.2,
    );
    match subsys.on_gnss_fix(&valid_obs, 1_300) {
        GnssMapsAction::Fix {
            lat_deg,
            lon_deg,
            heading_deg,
            speed_mps,
            ..
        } => {
            assert!((lat_deg - 43.073_051).abs() < 1e-6);
            assert!((lon_deg + 89.401_230).abs() < 1e-6);
            assert!((heading_deg - 180.25).abs() < 1e-2);
            assert!((speed_mps - 12.5).abs() < 1e-2);
        }
        other => panic!("expected GnssMapsAction::Fix, got {other:?}"),
    }
    assert!(
        subsys.outbox_continuity.is_empty(),
        "LocationControl active=false must not emit SendLocation"
    );

    subsys.on_continuity_event(
        ContinuityEvent::LocationControl {
            active: true,
            mask: NmeaSentenceMask::iap2_standard(),
        },
        1_400,
        &mut eng,
        1.4,
    );
    let _ = subsys.on_gnss_fix(&valid_obs, 1_500);
    let cmds: Vec<_> = subsys.outbox_continuity.drain(..).collect();
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        ContinuityCommand::SendLocation {
            fix,
            nmea_sentences,
        } => {
            assert_eq!(fix.fix_quality, CarPlayGnssFixQuality::GpsFix);
            assert_eq!(fix.satellites, 9);
            assert_eq!(fix.timestamp_utc_ms, 1_775_845_797_000);
            assert!((fix.speed_kph - 45.0).abs() < 0.05);
            assert_eq!(nmea_sentences.len(), 3, "expected [GPGGA, GPRMC, GPHDT]");
            assert!(nmea_sentences[0].starts_with("$GPGGA,"));
            assert!(nmea_sentences[1].starts_with("$GPRMC,"));
            assert!(
                nmea_sentences[2].starts_with("$GPHDT,180.3,T*"),
                "unexpected HDT: {}",
                nmea_sentences[2]
            );
            for s in nmea_sentences {
                assert!(s.ends_with("\r\n"), "canonical CRLF expected: {s:?}");
                assert!(verify_nmea_sentence(s), "checksum must verify: {s:?}");
            }
        }
        other => panic!("expected SendLocation, got {other:?}"),
    }
}

#[test]
fn wave11b_gnss_fix_handles_multi_constellation_filtering_and_lost_edge() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let valid_obs = sample_valid_gnss_obs();
    let invalid_obs = GnssFixObservation::default();
    subsys.on_continuity_event(
        ContinuityEvent::LocationControl {
            active: true,
            mask: NmeaSentenceMask::iap2_standard(),
        },
        1_400,
        &mut eng,
        1.4,
    );
    let _ = subsys.on_gnss_fix(&valid_obs, 1_500);
    subsys.outbox_continuity.clear();

    let mut gn_obs = valid_obs;
    gn_obs.heading_mdeg = None;
    gn_obs.nmea_sentences = vec![
        greenlight_carplay::format_nmea_sentence(
            "GNGGA,182958.00,4304.3831,N,08924.0738,W,2,11,0.90,265.4,M,-34.2,M,,",
        )
        .trim_end()
        .to_owned(),
        "$GPRMC,182958.00,V,4304.3831,N,08924.0738,W,0.0,0.0,100426,,,N*00".to_owned(),
        greenlight_carplay::format_nmea_sentence(
            "GLGGA,182958.00,4304.3831,N,08924.0738,W,1,08,1.1,265.4,M,-34.2,M,,",
        )
        .trim_end()
        .to_owned(),
    ];
    match subsys.on_gnss_fix(&gn_obs, 2_500) {
        GnssMapsAction::Fix { heading_deg, .. } => {
            assert!((heading_deg - 180.25).abs() < 1e-2);
        }
        other => panic!("expected Fix preserving heading, got {other:?}"),
    }
    match subsys.outbox_continuity.pop_front() {
        Some(ContinuityCommand::SendLocation { nmea_sentences, .. }) => {
            assert_eq!(
                nmea_sentences.len(),
                2,
                "expected [$GNGGA, synthesized $GPRMC] and NO fake $GPHDT when heading is absent"
            );
            assert!(nmea_sentences[0].starts_with("$GNGGA,"));
            assert!(nmea_sentences[1].starts_with("$GPRMC,"));
            assert!(verify_nmea_sentence(&nmea_sentences[0]));
            assert!(verify_nmea_sentence(&nmea_sentences[1]));
        }
        other => panic!("expected SendLocation, got {other:?}"),
    }

    assert_eq!(
        subsys.on_gnss_fix(&invalid_obs, 3_500),
        GnssMapsAction::Lost
    );
    assert!(subsys.outbox_continuity.is_empty());
    assert_eq!(
        subsys.on_gnss_fix(&invalid_obs, 4_500),
        GnssMapsAction::None
    );
    assert!(subsys.outbox_continuity.is_empty());
}

#[test]
fn location_control_disconnect_clears_streaming_and_mask_fail_closed() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Enable selective LocationControl even without an active CarPlay session, then drop
    // `/run/cprxd/control.sock`: BOTH `location_streaming` and `location_mask` must reset!
    subsys.on_continuity_event(
        ContinuityEvent::LocationControl {
            active: true,
            mask: NmeaSentenceMask {
                gpgga: true,
                gprmc: true,
                gpvtg: false,
                gphdt: false,
            },
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert!(subsys.is_location_streaming());
    assert!(subsys.active_location_mask().gpgga && subsys.active_location_mask().gprmc);

    subsys.on_continuity_disconnected(1_500, &mut eng, 1.5);
    assert!(!subsys.is_location_streaming());
    assert_eq!(subsys.active_location_mask(), NmeaSentenceMask::empty());

    // Subsequent valid GNSS fix MUST NOT emit `SendLocation` after disconnect.
    subsys.outbox_continuity.clear();
    let obs = GnssFixObservation {
        observed_mono_ms: 2_000,
        utc_ms: Some(1_765_315_200_000),
        fix_quality: MzdGnssFixQuality::Gps,
        satellites: 9,
        lat_e7: Some(430_747_000),
        lon_e7: Some(-894_012_000),
        alt_mm: Some(266_000),
        geoid_sep_mm: Some(-34_000),
        speed_cm_s: Some(640),
        heading_mdeg: Some(180_500),
        hdop_e2: Some(90),
        nmea_sentences: Vec::new(),
    };
    assert!(matches!(
        subsys.on_gnss_fix(&obs, 2_000),
        GnssMapsAction::Fix { .. }
    ));
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SendLocation { .. })),
        "must not emit SendLocation after continuity disconnect"
    );

    // Re-enable LocationControl with active=false and bogus mask bits -> mask forced zero!
    subsys.on_continuity_event(
        ContinuityEvent::LocationControl {
            active: false,
            mask: NmeaSentenceMask::all(),
        },
        2_500,
        &mut eng,
        2.5,
    );
    assert!(!subsys.is_location_streaming());
    assert_eq!(subsys.active_location_mask(), NmeaSentenceMask::empty());
}
