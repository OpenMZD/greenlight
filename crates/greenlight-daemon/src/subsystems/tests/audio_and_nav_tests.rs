// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for Bose/non-Bose Nav gain & split hold, ACC speaker audio readiness,
//! CarPlay route-guidance HUD formatting/dedup, and phone wall-clock updates.

use super::base_route_guidance;
use crate::clock_sync::{PhoneTimeObservation, PhoneTimeUpdate};
use crate::subsystems::*;
use greenlight_carplay::{
    ButtonRouterConfig, CarPlayManeuverType, CarPlayRouteState, ContinuityCommand, ContinuityEvent,
};
use greenlight_kodo::state::KodoEngine;
use mzd_protocol::{HalCommand, HudGuidanceSource};

#[test]
fn wave19c_bose_nav_gain_unity_and_nav_split_hold_with_80ms_tail() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    subsys.outbox_continuity.clear();

    // 1. Non-Bose car applies Mazda Nav gain curve (+12.0 dB at max step 63/63).
    subsys.on_nav_volume_ui(63, 63);
    let non_bose_cmds: Vec<_> = subsys.outbox_continuity.drain(..).collect();
    assert_eq!(
        non_bose_cmds,
        vec![ContinuityCommand::SetNavGain { gain_db: 12.0 }]
    );

    // 2. Bose amp discovered mid-boot (real-car `bose=false -> bose=true` transition!):
    //    IMMEDIATELY resets `SetNavGain` to `0.0 dB` AND enables `SetNavSplit { enabled: true, hold: false }`.
    subsys.on_bose_amp_changed(true, 1_000);
    let bose_init_cmds: Vec<_> = subsys.outbox_continuity.drain(..).collect();
    assert_eq!(
        bose_init_cmds,
        vec![
            ContinuityCommand::SetNavGain { gain_db: 0.0 },
            ContinuityCommand::SetNavSplit {
                enabled: true,
                hold: false,
            },
        ]
    );

    // 3. Subsequent Nav volume turns on Bose MUST NEVER send +12 dB (stays deduplicated at 0.0 dB!).
    subsys.on_nav_volume_ui(63, 63);
    subsys.on_nav_volume_ui(10, 63);
    assert!(
        subsys.outbox_continuity.is_empty(),
        "Bose nav volume changes must never emit software gain boost/attenuation: {:?}",
        subsys.outbox_continuity
    );

    // 4. Nav Volume HUD opens -> immediately sets `SetNavSplit { enabled: true, hold: true }`.
    subsys.sync_nav_hud_hold(true, 2_000);
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::SetNavSplit {
            enabled: true,
            hold: true,
        }]
    );

    // 5. Nav Volume HUD dismisses at t=5000 -> holds Ch 0 LEFT clear for 80 ms tail so Bose
    //    drops `0x0187` BEFORE `cprxd` restores Music onto Ch 0 LEFT!
    subsys.sync_nav_hud_hold(false, 5_000);
    subsys.tick(5_079, &mut eng, 5.079);
    assert!(
        subsys.outbox_continuity.is_empty(),
        "hold must stay asserted throughout the 80 ms Bose 0x0187 drop tail"
    );
    subsys.tick(5_080, &mut eng, 5.080);
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::SetNavSplit {
            enabled: true,
            hold: false,
        }]
    );

    // 6. Continuity reconnect re-syncs unity `SetNavGain(0.0)` and `SetNavSplit(true, false)`.
    subsys.on_continuity_disconnected(6_000, &mut eng, 6.0);
    subsys.outbox_continuity.clear();
    subsys.on_continuity_connected();
    let reconn_cmds: Vec<_> = subsys.outbox_continuity.drain(..).collect();
    assert!(reconn_cmds.contains(&ContinuityCommand::SetNavGain { gain_db: 0.0 }));
    assert!(reconn_cmds.contains(&ContinuityCommand::SetNavSplit {
        enabled: true,
        hold: false,
    }));
}

#[test]
fn wave21c_boot_emits_exactly_one_set_nav_split_across_pre_connect_and_hello() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Pre-connect HAL events (`HalFrame::Hello` + `HalEvent::Audio` + `VolumeUi` + HUD sync)
    //    record local state without pre-queueing stale `SetNavSplit` / `SetNavGain` commands!
    subsys.on_bose_amp_changed(true, 100);
    subsys.on_bose_amp_changed(true, 150);
    subsys.on_nav_volume_ui(40, 63);
    subsys.sync_nav_hud_hold(false, 200);
    assert!(
        subsys.outbox_continuity.is_empty(),
        "pre-connect Bose/Nav state updates must not queue duplicate commands before connect: {:?}",
        subsys.outbox_continuity
    );

    // 2. `/run/cprxd/control.sock` connects -> emits strictly 1 `SetNavSplit` + 1 `SetNavGain`.
    subsys.on_continuity_connected();
    // 3. Follow-up `ContinuityEvent::Hello` 1 ms later on the same connection MUST NOT
    //    re-clear dedup latches or duplicate `SetNavSplit` / `SetNavGain` / `SetNightMode`!
    subsys.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.1.0".into(),
            capabilities: vec!["pairing_control".into()],
        },
        300,
        &mut eng,
        0.3,
    );
    let boot_cmds: Vec<_> = subsys.outbox_continuity.drain(..).collect();
    let split_count = boot_cmds
        .iter()
        .filter(|c| {
            matches!(
                c,
                ContinuityCommand::SetNavSplit {
                    enabled: true,
                    hold: false
                }
            )
        })
        .count();
    let gain_count = boot_cmds
        .iter()
        .filter(|c| matches!(c, ContinuityCommand::SetNavGain { gain_db } if gain_db.abs() < 0.01))
        .count();
    assert_eq!(
        split_count, 1,
        "boot must emit strictly 1 SetNavSplit (never 3x): {boot_cmds:?}"
    );
    assert_eq!(
        gain_count, 1,
        "boot must emit strictly 1 SetNavGain(0.0): {boot_cmds:?}"
    );

    // 4. Subsequent disconnect + reconnect + follow-up Hello re-syncs cleanly once again!
    subsys.on_continuity_disconnected(1_000, &mut eng, 1.0);
    subsys.on_bose_amp_changed(true, 1_100);
    assert!(
        subsys.outbox_continuity.is_empty(),
        "disconnected Bose update must wait for reconnect sync: {:?}",
        subsys.outbox_continuity
    );
    subsys.on_continuity_connected();
    subsys.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.1.0".into(),
            capabilities: vec![],
        },
        1_200,
        &mut eng,
        1.2,
    );
    let reconn_cmds: Vec<_> = subsys.outbox_continuity.drain(..).collect();
    let reconn_split_count = reconn_cmds
        .iter()
        .filter(|c| {
            matches!(
                c,
                ContinuityCommand::SetNavSplit {
                    enabled: true,
                    hold: false
                }
            )
        })
        .count();
    assert_eq!(
        reconn_split_count, 1,
        "reconnect + Hello must emit strictly 1 SetNavSplit: {reconn_cmds:?}"
    );

    // 5. Direct `ContinuityEvent::Hello` without prior `on_continuity_connected()` still syncs
    //    once, while a repeated `Hello` on the same connection stays a no-op.
    let mut direct_hello = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    direct_hello.on_bose_amp_changed(true, 100);
    assert!(direct_hello.outbox_continuity.is_empty());
    direct_hello.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.1.0".into(),
            capabilities: vec![],
        },
        200,
        &mut eng,
        0.2,
    );
    direct_hello.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.1.0".into(),
            capabilities: vec![],
        },
        210,
        &mut eng,
        0.21,
    );
    let direct_split_count = direct_hello
        .outbox_continuity
        .drain(..)
        .filter(|c| {
            matches!(
                c,
                ContinuityCommand::SetNavSplit {
                    enabled: true,
                    hold: false
                }
            )
        })
        .count();
    assert_eq!(direct_split_count, 1);
}

#[test]
fn wave27_route_guidance_hud_fidelity_and_dedup() {
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();

    // 1. Idle `NotSet` / `Cancelled` / `Paused` before any active HUD emits zero `ClearHud`.
    for state in [
        CarPlayRouteState::NotSet,
        CarPlayRouteState::Cancelled,
        CarPlayRouteState::Paused,
    ] {
        let g = base_route_guidance(state, CarPlayManeuverType::NoTurn);
        subsys.on_continuity_event(
            ContinuityEvent::RouteGuidance { guidance: g },
            100,
            &mut eng,
            0.1,
        );
    }
    assert!(subsys.outbox_hal.is_empty());

    // 2. Active standard turn forwards maneuver, distance, road name, and `speed_limit_kph`.
    let mut active = base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Right);
    active.distance_to_maneuver_m = Some(250);
    active.road_name = Some("  E Washington Ave\n ".into());
    active.current_road_name = Some("S Blair St".into());
    active.speed_limit_kph = Some(50);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: active.clone(),
        },
        200,
        &mut eng,
        0.2,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "Right".into(),
            distance_m: 250,
            road: Some("E Washington Ave".into()),
            speed_limit_kph: Some(50),
        })
    );

    // Identical duplicate is deduplicated (0 HAL commands).
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: active.clone(),
        },
        250,
        &mut eng,
        0.25,
    );
    assert!(subsys.outbox_hal.is_empty());

    // Road fallback: empty `road_name` -> `current_road_name`.
    let mut fallback = active.clone();
    fallback.road_name = Some("   ".into());
    fallback.distance_to_maneuver_m = Some(200);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: fallback },
        300,
        &mut eng,
        0.3,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "Right".into(),
            distance_m: 200,
            road: Some("S Blair St".into()),
            speed_limit_kph: Some(50),
        })
    );

    // 3. High-fidelity raw iAP2 codes (`OnRamp`, `Ferry`, `ExitFerry`, `ArriveLeft`, `ArriveRight`).
    for (raw_code, fallback_maneuver, expected) in [
        (9u16, CarPlayManeuverType::MergeRight, "OnRamp"),
        (15u16, CarPlayManeuverType::Straight, "Ferry"),
        (16u16, CarPlayManeuverType::Straight, "ExitFerry"),
        (24u16, CarPlayManeuverType::Arrive, "ArriveLeft"),
        (25u16, CarPlayManeuverType::Arrive, "ArriveRight"),
    ] {
        let mut g = base_route_guidance(CarPlayRouteState::Active, fallback_maneuver);
        g.maneuver_raw_code = Some(raw_code);
        g.distance_to_maneuver_m = Some(100);
        g.destination_name = Some("Capitol Square".into());
        subsys.on_continuity_event(
            ContinuityEvent::RouteGuidance { guidance: g },
            400,
            &mut eng,
            0.4,
        );
        let cmd = subsys.outbox_hal.pop_front();
        let expected_road = if matches!(expected, "ArriveLeft" | "ArriveRight") {
            Some("Capitol Square".into())
        } else {
            None
        };
        assert_eq!(
            cmd,
            Some(HalCommand::SetHudNav {
                source: HudGuidanceSource::Carplay,
                maneuver: expected.into(),
                distance_m: 100,
                road: expected_road,
                speed_limit_kph: None,
            })
        );
    }
}

#[test]
fn route_guidance_roundabout_angle_and_exit_encoding() {
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();

    // Roundabout encoding: RHT angle, LHT angle, junction_type=1 angle, and exit-number fallback.
    let mut rht_angle = base_route_guidance(
        CarPlayRouteState::Active,
        CarPlayManeuverType::RoundaboutExit { exit_number: 2 },
    );
    rht_angle.distance_to_maneuver_m = Some(150);
    rht_angle.driving_side_left = Some(false);
    rht_angle.junction_type = Some(1);
    rht_angle.junction_exit_angle_deg = Some(-90);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: rht_angle,
        },
        500,
        &mut eng,
        0.5,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "RoundaboutAngle:R:-90".into(),
            distance_m: 150,
            road: None,
            speed_limit_kph: None,
        })
    );

    let mut lht_angle = base_route_guidance(
        CarPlayRouteState::Active,
        CarPlayManeuverType::RoundaboutExit { exit_number: 3 },
    );
    lht_angle.distance_to_maneuver_m = Some(140);
    lht_angle.driving_side_left = Some(true);
    lht_angle.junction_type = Some(1);
    lht_angle.junction_exit_angle_deg = Some(90);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: lht_angle,
        },
        550,
        &mut eng,
        0.55,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "RoundaboutAngle:L:90".into(),
            distance_m: 140,
            road: None,
            speed_limit_kph: None,
        })
    );

    let mut junc_angle =
        base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Straight);
    junc_angle.distance_to_maneuver_m = Some(130);
    junc_angle.junction_type = Some(1);
    junc_angle.junction_exit_angle_deg = Some(-45);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: junc_angle,
        },
        575,
        &mut eng,
        0.575,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "RoundaboutAngle:R:-45".into(),
            distance_m: 130,
            road: None,
            speed_limit_kph: None,
        })
    );

    let mut exit_only = base_route_guidance(
        CarPlayRouteState::Active,
        CarPlayManeuverType::RoundaboutExit { exit_number: 0 },
    );
    exit_only.distance_to_maneuver_m = Some(120);
    exit_only.driving_side_left = Some(true);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: exit_only,
        },
        590,
        &mut eng,
        0.59,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "RoundaboutExit:L:1".into(),
            distance_m: 120,
            road: None,
            speed_limit_kph: None,
        })
    );
}

#[test]
fn route_guidance_rerouting_and_arrived() {
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();

    // `Rerouting` with `NoTurn` + `None` distance keeps HUD quiet/unchanged;
    //    `Rerouting` with a real maneuver passes through normally.
    let quiet_reroute =
        base_route_guidance(CarPlayRouteState::Rerouting, CarPlayManeuverType::NoTurn);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: quiet_reroute,
        },
        600,
        &mut eng,
        0.6,
    );
    assert!(subsys.outbox_hal.is_empty());

    let mut active_reroute =
        base_route_guidance(CarPlayRouteState::Rerouting, CarPlayManeuverType::Left);
    active_reroute.distance_to_maneuver_m = Some(90);
    active_reroute.road_name = Some("State St".into());
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: active_reroute,
        },
        650,
        &mut eng,
        0.65,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "Left".into(),
            distance_m: 90,
            road: Some("State St".into()),
            speed_limit_kph: None,
        })
    );

    // 6. `Arrived` emits `Arrive` / `ArriveLeft` / `ArriveRight` with destination fallback!
    let mut arrived = base_route_guidance(CarPlayRouteState::Arrived, CarPlayManeuverType::Arrive);
    arrived.destination_name = Some("Home".into());
    arrived.road_name = Some("Maple St".into());
    arrived.speed_limit_kph = Some(40);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: arrived },
        700,
        &mut eng,
        0.7,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "Arrive".into(),
            distance_m: 0,
            road: Some("Home".into()),
            speed_limit_kph: Some(40),
        })
    );

    let mut arrived_left =
        base_route_guidance(CarPlayRouteState::Arrived, CarPlayManeuverType::Arrive);
    arrived_left.maneuver_raw_code = Some(24);
    arrived_left.road_name = Some("Maple St".into());
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: arrived_left,
        },
        720,
        &mut eng,
        0.72,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "ArriveLeft".into(),
            distance_m: 0,
            road: Some("Maple St".into()),
            speed_limit_kph: None,
        })
    );

    let mut arrived_right =
        base_route_guidance(CarPlayRouteState::Arrived, CarPlayManeuverType::ArriveRight);
    arrived_right.maneuver_raw_code = Some(25);
    arrived_right.destination_name = Some("Coffee Shop".into());
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: arrived_right,
        },
        740,
        &mut eng,
        0.74,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "ArriveRight".into(),
            distance_m: 0,
            road: Some("Coffee Shop".into()),
            speed_limit_kph: None,
        })
    );
}

#[test]
fn route_guidance_cancel_and_session_disconnect_clear() {
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();
    let mut active = base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Right);
    active.distance_to_maneuver_m = Some(250);
    active.road_name = Some("  E Washington Ave\n ".into());
    active.current_road_name = Some("S Blair St".into());
    active.speed_limit_kph = Some(50);

    // Seed an active HUD turn before verifying cancel clears once.
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: active.clone(),
        },
        750,
        &mut eng,
        0.75,
    );
    assert!(matches!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav { .. })
    ));

    // `Cancelled` clears once; repeat `NotSet` / `Paused` does NOT spam `ClearHud`.
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: base_route_guidance(
                CarPlayRouteState::Cancelled,
                CarPlayManeuverType::NoTurn,
            ),
        },
        800,
        &mut eng,
        0.8,
    );
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::ClearHud {
            source: HudGuidanceSource::Carplay,
        })
    );
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: base_route_guidance(CarPlayRouteState::NotSet, CarPlayManeuverType::NoTurn),
        },
        850,
        &mut eng,
        0.85,
    );
    assert!(subsys.outbox_hal.is_empty());

    // 8. `SessionState { connected: false }` auto-clears active CarPlay HUD exactly once!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            bt_mac: None,
        },
        900,
        &mut eng,
        0.9,
    );
    subsys.outbox_hal.clear();
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: active },
        950,
        &mut eng,
        0.95,
    );
    assert!(matches!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav { .. })
    ));
    subsys.outbox_hal.clear();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            bt_mac: None,
        },
        1_000,
        &mut eng,
        1.0,
    );
    let clear_count = subsys
        .outbox_hal
        .iter()
        .filter(|c| {
            matches!(
                c,
                HalCommand::ClearHud {
                    source: HudGuidanceSource::Carplay
                }
            )
        })
        .count();
    assert_eq!(clear_count, 1);

    // Repeated disconnect must NOT emit another `ClearHud`.
    subsys.outbox_hal.clear();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            bt_mac: None,
        },
        1_050,
        &mut eng,
        1.05,
    );
    assert!(subsys.outbox_hal.is_empty());
}

#[test]
fn set_audio_output_ready_pre_acc_edge_dedup_and_reconnect_resync() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Stealth Pre-Wake before control.sock connects: stores ready=false without queueing.
    subsys.set_audio_output_ready(false);
    assert!(!subsys.is_audio_output_ready());
    assert!(subsys.outbox_continuity.is_empty());

    // 2. control.sock connects -> immediately pushes SetAudioOutputReady { ready: false }.
    subsys.on_continuity_connected();
    let ready_cmds: Vec<bool> = subsys
        .outbox_continuity
        .iter()
        .filter_map(|c| match c {
            ContinuityCommand::SetAudioOutputReady { ready } => Some(*ready),
            _ => None,
        })
        .collect();
    assert_eq!(ready_cmds, vec![false]);

    // 3. Follow-up Hello and duplicate set_audio_output_ready(false) must NOT spam.
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.4.1".into(),
            capabilities: vec![],
        },
        100,
        &mut eng,
        0.1,
    );
    subsys.set_audio_output_ready(false);
    assert!(subsys.outbox_continuity.is_empty());

    // 4. ACC-ON -> emits SetAudioOutputReady { ready: true } once (deduplicated).
    subsys.set_audio_output_ready(true);
    subsys.set_audio_output_ready(true);
    let ready_cmds: Vec<bool> = subsys
        .outbox_continuity
        .iter()
        .filter_map(|c| match c {
            ContinuityCommand::SetAudioOutputReady { ready } => Some(*ready),
            _ => None,
        })
        .collect();
    assert_eq!(ready_cmds, vec![true]);

    // 5. cprxd disconnect + reconnect via Hello resyncs exact current state (`true`).
    subsys.on_continuity_disconnected(500, &mut eng, 0.5);
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.4.1".into(),
            capabilities: vec![],
        },
        600,
        &mut eng,
        0.6,
    );
    let ready_cmds: Vec<bool> = subsys
        .outbox_continuity
        .iter()
        .filter_map(|c| match c {
            ContinuityCommand::SetAudioOutputReady { ready } => Some(*ready),
            _ => None,
        })
        .collect();
    assert_eq!(ready_cmds, vec![true]);
}

#[test]
fn continuity_time_observation_and_disconnect_queue_phone_time_updates() {
    use greenlight_carplay::TimeObservationSource;

    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    subsys.on_continuity_event(
        ContinuityEvent::TimeObservation {
            source: TimeObservationSource::Iap2DeviceTime,
            valid: true,
            observed_mono_ms: 1_234,
            utc_ms: Some(1_765_315_200_000),
            utc_offset_min: Some(-360),
            dst_offset_min: Some(0),
            uncertainty_ms: Some(1_000),
        },
        1_240,
        &mut eng,
        1.24,
    );
    let updates: Vec<_> = subsys.drain_phone_time_updates().collect();
    assert_eq!(
        updates,
        vec![PhoneTimeUpdate::Observation(PhoneTimeObservation {
            source: TimeObservationSource::Iap2DeviceTime,
            valid: true,
            observed_mono_ms: 1_234,
            utc_ms: Some(1_765_315_200_000),
            utc_offset_min: Some(-360),
            dst_offset_min: Some(0),
            uncertainty_ms: Some(1_000),
        })]
    );

    // Session disconnect queues `PhoneTimeUpdate::Disconnected`.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            bt_mac: None,
        },
        2_000,
        &mut eng,
        2.0,
    );
    assert_eq!(
        subsys.drain_phone_time_updates().collect::<Vec<_>>(),
        vec![PhoneTimeUpdate::Disconnected]
    );

    // Continuity socket EOF also queues `PhoneTimeUpdate::Disconnected`.
    subsys.on_continuity_disconnected(3_000, &mut eng, 3.0);
    assert_eq!(
        subsys.drain_phone_time_updates().collect::<Vec<_>>(),
        vec![PhoneTimeUpdate::Disconnected]
    );
}

#[test]
fn hud_nav_suppresses_tx_during_reverse_defers_latest_and_flushes_on_exit() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Active guidance before Reverse transmits immediately.
    let mut g1 = base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Left);
    g1.distance_to_maneuver_m = Some(400);
    g1.road_name = Some("Oak St".into());
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: g1 },
        100,
        &mut eng,
        0.1,
    );
    assert!(matches!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            distance_m: 400,
            ..
        })
    ));

    // 2. Engage Reverse: subsequent RouteGuidance updates MUST NOT emit SetHudNav over hal.sock.
    subsys.sync_reverse_state(true, 200, &mut eng, 0.2);
    subsys.outbox_hal.clear();

    let mut g2 = base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Right);
    g2.distance_to_maneuver_m = Some(250);
    g2.road_name = Some("Maple Ave".into());
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: g2 },
        250,
        &mut eng,
        0.25,
    );

    let mut g3 = base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::SharpRight);
    g3.distance_to_maneuver_m = Some(80);
    g3.road_name = Some("Pine Rd".into());
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: g3 },
        300,
        &mut eng,
        0.30,
    );
    assert!(
        subsys.outbox_hal.is_empty(),
        "SetHudNav must be suppressed while hardware Reverse is engaged"
    );

    // 3. Disengage Reverse: only the latest deferred update (g3) flushes immediately!
    subsys.sync_reverse_state(false, 400, &mut eng, 0.40);
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "SharpRight".into(),
            distance_m: 80,
            road: Some("Pine Rd".into()),
            speed_limit_kph: None,
        })
    );
    assert!(subsys.outbox_hal.is_empty());

    // 4. Route cancellation during Reverse drops deferred guidance cleanly with 0 redundant
    //    `ClearHud` (since `mzdd` already cleared the ADD HUD on Reverse entry) and emits 0
    //    commands when exiting Reverse.
    subsys.sync_reverse_state(true, 500, &mut eng, 0.50);
    let mut g4 = base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Straight);
    g4.distance_to_maneuver_m = Some(600);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: g4 },
        520,
        &mut eng,
        0.52,
    );
    assert!(subsys.outbox_hal.is_empty());
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: base_route_guidance(
                CarPlayRouteState::Cancelled,
                CarPlayManeuverType::NoTurn,
            ),
        },
        550,
        &mut eng,
        0.55,
    );
    assert!(
        subsys.outbox_hal.is_empty(),
        "mzdd already cleared ADD HUD on Reverse entry; cancel during Reverse must not emit redundant ClearHud"
    );
    subsys.sync_reverse_state(false, 600, &mut eng, 0.60);
    assert!(
        subsys.outbox_hal.is_empty(),
        "cancelled deferred guidance must not flush after exiting Reverse"
    );

    // 5. Same-tick outbox recapture helper defers queued SetHudNav until Reverse clears.
    subsys.defer_hud_nav_while_reverse(HalCommand::SetHudNav {
        source: HudGuidanceSource::Carplay,
        maneuver: "Left".into(),
        distance_m: 120,
        road: Some("Main St".into()),
        speed_limit_kph: Some(50),
    });
    assert!(subsys.outbox_hal.is_empty());
    subsys.sync_reverse_state(false, 700, &mut eng, 0.70);
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(HalCommand::SetHudNav {
            source: HudGuidanceSource::Carplay,
            maneuver: "Left".into(),
            distance_m: 120,
            road: Some("Main St".into()),
            speed_limit_kph: Some(50),
        })
    );
}

#[test]
fn hud_nav_restores_active_guidance_after_reverse_with_zero_or_identical_updates() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Active guidance before Reverse transmits immediately.
    let mut g_hold = base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Right);
    g_hold.distance_to_maneuver_m = Some(320);
    g_hold.road_name = Some("Cedar Ln".into());
    g_hold.speed_limit_kph = Some(40);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: g_hold.clone(),
        },
        100,
        &mut eng,
        0.10,
    );
    let expected = HalCommand::SetHudNav {
        source: HudGuidanceSource::Carplay,
        maneuver: "Right".into(),
        distance_m: 320,
        road: Some("Cedar Ln".into()),
        speed_limit_kph: Some(40),
    };
    assert_eq!(subsys.outbox_hal.pop_front(), Some(expected.clone()));

    // 2. Shift into Reverse -> 0 guidance updates -> shift back into Drive:
    //    `mzdd` cleared the ADD HUD on Reverse entry, so exiting Reverse MUST re-emit `SetHudNav`.
    subsys.sync_reverse_state(true, 200, &mut eng, 0.20);
    assert!(subsys.outbox_hal.is_empty());
    subsys.sync_reverse_state(false, 300, &mut eng, 0.30);
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(expected.clone()),
        "exiting Reverse after 0 updates must immediately restore active ADD HUD guidance"
    );

    // 3. Shift into Reverse -> identical guidance re-sent -> shift back into Drive:
    //    exiting Reverse MUST still restore `SetHudNav`.
    subsys.sync_reverse_state(true, 400, &mut eng, 0.40);
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance { guidance: g_hold },
        450,
        &mut eng,
        0.45,
    );
    assert!(subsys.outbox_hal.is_empty());
    subsys.sync_reverse_state(false, 500, &mut eng, 0.50);
    assert_eq!(
        subsys.outbox_hal.pop_front(),
        Some(expected),
        "exiting Reverse after identical guidance re-emission must still restore ADD HUD"
    );

    // 4. Same-tick outbox recapture clears `last_sent` so cancellation before Reverse exit emits
    //    0 redundant `ClearHud` and 0 commands on Reverse exit.
    subsys.defer_hud_nav_while_reverse(HalCommand::SetHudNav {
        source: HudGuidanceSource::Carplay,
        maneuver: "Left".into(),
        distance_m: 120,
        road: Some("Main St".into()),
        speed_limit_kph: Some(50),
    });
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: base_route_guidance(
                CarPlayRouteState::Cancelled,
                CarPlayManeuverType::NoTurn,
            ),
        },
        550,
        &mut eng,
        0.55,
    );
    assert!(subsys.outbox_hal.is_empty());
    subsys.sync_reverse_state(false, 600, &mut eng, 0.60);
    assert!(subsys.outbox_hal.is_empty());
}
