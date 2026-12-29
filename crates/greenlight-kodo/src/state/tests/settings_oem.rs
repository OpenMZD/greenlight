use super::*;
use mzd_protocol::{
    AudioEqDescriptor, AudioEqParam, CapabilitySupport, GuestStorageBacking, GuestStorageInfo,
    HalHello, IgnitionState, VehicleGear, VehicleRegion, VehicleSettingDescriptor,
    VehicleSettingKey, VehicleSettingValue,
};

fn eq_desc(param: AudioEqParam, support: CapabilitySupport, live_tx: bool) -> AudioEqDescriptor {
    let (min, max) = audio_eq_bounds(param);
    AudioEqDescriptor {
        param,
        support,
        min,
        max,
        default: 0,
        live_tx,
    }
}

fn bcm_desc(
    key: VehicleSettingKey,
    support: CapabilitySupport,
    live_tx: bool,
) -> VehicleSettingDescriptor {
    let mut desc = key.verified_descriptor(live_tx);
    desc.support = support;
    desc
}

fn bcm_default_value(key: VehicleSettingKey) -> VehicleSettingValue {
    if key.is_bool() {
        VehicleSettingValue::Bool(vehicle_setting_default_i32(key) != 0)
    } else {
        VehicleSettingValue::Int(vehicle_setting_default_i32(key))
    }
}

fn make_base_hal_hello() -> HalHello {
    HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: true,
        hud_support: CapabilitySupport::OptInExperimental,
        hud_live_tx_enabled: true,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: 0,
        audio_eq: AUDIO_EQ_UI_ORDER
            .iter()
            .map(|&p| eq_desc(p, CapabilitySupport::OptInExperimental, true))
            .collect(),
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .map(|&k| bcm_desc(k, CapabilitySupport::OptInExperimental, true))
            .collect(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    }
}

fn make_veh_state(keys: &[VehicleSettingKey], hud_verified: bool) -> KodoVehicleState {
    let hello = HalHello {
        has_hud: hud_verified,
        hud_support: if hud_verified {
            CapabilitySupport::Verified
        } else {
            CapabilitySupport::Unsupported
        },
        hud_live_tx_enabled: hud_verified,
        verified_bcm_mask: keys.iter().fold(0u32, |acc, &k| acc | k.mask_bit()),
        audio_eq: Vec::new(),
        vehicle_settings: keys
            .iter()
            .map(|&k| bcm_desc(k, CapabilitySupport::Verified, true))
            .collect(),
        ..make_base_hal_hello()
    };
    KodoVehicleState::from_hal_hello(&hello, 70, |_| 0, bcm_default_value)
}

fn assert_issue31_std_eq_trim(eng: &mut KodoEngine, hello_default: &HalHello, t: f64) {
    let hello_std_eq = HalHello {
        bose_amp: false,
        audio_eq: AUDIO_EQ_UI_ORDER
            .iter()
            .map(|&p| {
                if matches!(p, AudioEqParam::Centerpoint | AudioEqParam::Audiopilot) {
                    eq_desc(p, CapabilitySupport::Unsupported, false)
                } else {
                    eq_desc(p, CapabilitySupport::Verified, true)
                }
            })
            .collect(),
        ..hello_default.clone()
    };
    let st_std_eq = KodoVehicleState::from_hal_hello(
        &hello_std_eq,
        60,
        |p| match p {
            AudioEqParam::Bass => 3,
            AudioEqParam::Fade => -4,
            _ => 0,
        },
        bcm_default_value,
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(st_std_eq), t + 0.02);
    assert_eq!(eng.settings_cats().len(), 4);
    let audio_rows_std: Vec<&str> = eng.settings_cats()[0]
        .rows
        .iter()
        .map(|r| r.label_str())
        .collect();
    assert_eq!(
        audio_rows_std,
        vec![
            "Bass",
            "Treble",
            "Fade",
            "Balance",
            "Speed Volume",
            "Nav Ducking",
            "Startup Vol Cap",
        ]
    );
    for (param, exp) in [
        (AudioEqParam::Bass, "+3"),
        (AudioEqParam::Fade, "R4"),
        (AudioEqParam::Balance, "Center"),
        (AudioEqParam::SpeedVolume, "Off"),
    ] {
        assert_eq!(
            format_slider_row(eng.find_setting_row(SettingRowId::AudioEq(param)).unwrap()).as_str(),
            exp
        );
    }
    assert!(matches!(
        eng.find_setting_row(SettingRowId::SystemAmplifier).map(|r| r.kind),
        Some(SettingKind::Info { val }) if val.as_str() == "Standard"
    ));
}

fn assert_issue31_full_5tab_trim(eng: &mut KodoEngine, hello_default: HalHello, t: f64) -> usize {
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.04);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        t + 0.05,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.06);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.07);
    assert_eq!(eng.frame().set_cat_idx, 1);

    let hello_full = HalHello {
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: true,
        audio_eq: AUDIO_EQ_UI_ORDER
            .iter()
            .map(|&p| eq_desc(p, CapabilitySupport::Verified, true))
            .collect(),
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .map(|&k| bcm_desc(k, CapabilitySupport::Verified, true))
            .collect(),
        ..hello_default
    };
    let st_full = KodoVehicleState::from_hal_hello(
        &hello_full,
        75,
        |p| match p {
            AudioEqParam::Bass => 3,
            AudioEqParam::Treble | AudioEqParam::Centerpoint => 1,
            AudioEqParam::Fade => 2,
            AudioEqParam::Balance => -3,
            AudioEqParam::SpeedVolume => 4,
            _ => 0,
        },
        |k| match k {
            VehicleSettingKey::HudHeight | VehicleSettingKey::DoorLockMode => {
                VehicleSettingValue::Int(2)
            }
            VehicleSettingKey::HudBrightness => VehicleSettingValue::Int(-4),
            VehicleSettingKey::WalkAwayLock => VehicleSettingValue::Bool(true),
            _ => bcm_default_value(k),
        },
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(st_full), t + 0.08);
    let tab_names: Vec<&str> = eng.settings_cats().iter().map(|c| c.name).collect();
    assert_eq!(
        tab_names,
        vec!["Audio", "Vehicle", "Display", "Phones", "System"]
    );
    assert_eq!(settings_cat_span(5), 156.0);
    assert_eq!(eng.frame().set_cat_idx, 2);
    assert_eq!(
        eng.settings_cats()[2].rows[eng.frame().set_row_idx].id,
        SettingRowId::DisplayNightTrim
    );
    let audio_rows_bose: Vec<&str> = eng.settings_cats()[0]
        .rows
        .iter()
        .map(|r| r.label_str())
        .collect();
    assert_eq!(
        audio_rows_bose,
        vec![
            "Bass",
            "Treble",
            "Fade",
            "Balance",
            "Centerpoint",
            "AudioPilot",
            "Speed Volume",
            "Nav Ducking",
            "Startup Vol Cap",
        ]
    );
    assert!(matches!(
        eng.find_setting_row(SettingRowId::SystemAmplifier).map(|r| r.kind),
        Some(SettingKind::Info { val }) if val.as_str() == "Bose External"
    ));
    let vehicle_rows: Vec<&str> = eng.settings_cats()[1]
        .rows
        .iter()
        .map(|r| r.label_str())
        .collect();
    assert_eq!(
        vehicle_rows,
        vec![
            "Active Driving Display",
            "Safety",
            "Door Locks",
            "Lighting",
            "Turn Signals & Wipers",
        ]
    );
    assert!(eng.is_vehicle_group_mode());
    let total_grouped: usize = VehicleSettingsGroup::ALL
        .iter()
        .map(|&g| eng.vehicle_group_rows(g).len())
        .sum();
    assert_eq!(total_grouped, VEHICLE_BCM_COUNT - SYSTEM_BCM_UI_ORDER.len());
    let sys_idx = eng.category_index(SettingCategoryId::System).unwrap();
    let sys_top: Vec<&str> = eng.settings_cats()[sys_idx]
        .rows
        .iter()
        .take(3)
        .map(|r| r.label_str())
        .collect();
    assert_eq!(
        sys_top,
        vec![
            "Distance Units",
            "Temperature Units",
            "Sync Avg Fuel & Trip A",
        ]
    );
    assert_eq!(total_grouped + 3, VEHICLE_BCM_COUNT);
    for (param, exp) in [
        (AudioEqParam::Fade, "F2"),
        (AudioEqParam::Balance, "L3"),
        (AudioEqParam::SpeedVolume, "4"),
    ] {
        assert_eq!(
            format_slider_row(eng.find_setting_row(SettingRowId::AudioEq(param)).unwrap()).as_str(),
            exp
        );
    }
    sys_idx
}

fn assert_issue31_semantic_actions_and_reverse(eng: &mut KodoEngine, sys_idx: usize, mut t: f64) {
    // 4. Semantic actions + silent hydration + FMVSS 111 0 ms Reverse
    let _ = eng.drain_actions().count();
    eng.set_setting_slider(0, 0, 4);
    eng.set_setting_cycle(0, 7, 2);
    let walk_away_row = eng
        .vehicle_group_rows(VehicleSettingsGroup::DoorLocks)
        .iter()
        .position(|r| r.id == SettingRowId::VehicleSetting(VehicleSettingKey::WalkAwayLock))
        .unwrap();
    let auto_relock_row = eng
        .vehicle_group_rows(VehicleSettingsGroup::DoorLocks)
        .iter()
        .position(|r| r.id == SettingRowId::VehicleSetting(VehicleSettingKey::AutoRelockTimeSec))
        .unwrap();
    eng.set_row_toggle_in(
        super::settings::SettingsRowTarget::VehicleGroup(VehicleSettingsGroup::DoorLocks),
        walk_away_row,
        false,
    );
    eng.set_row_cycle_in(
        super::settings::SettingsRowTarget::VehicleGroup(VehicleSettingsGroup::DoorLocks),
        auto_relock_row,
        2,
    );
    eng.set_setting_cycle(sys_idx, 0, 0);
    let actions: Vec<KodoAction> = eng.drain_actions().collect();
    for expected in [
        KodoAction::SetAudioEq {
            param: AudioEqParam::Bass,
            value: 4,
        },
        KodoAction::SettingChanged {
            cat_idx: CAT_AUDIO,
            row_idx: AUDIO_ROW_NAV_DUCKING,
            value: 2,
        },
        KodoAction::SetVehicleSetting {
            key: VehicleSettingKey::WalkAwayLock,
            value: KodoSettingValue::Bool(false),
        },
        KodoAction::SetVehicleSetting {
            key: VehicleSettingKey::AutoRelockTimeSec,
            value: KodoSettingValue::Int(90),
        },
        KodoAction::SetVehicleSetting {
            key: VehicleSettingKey::DistanceUnitMiles,
            value: KodoSettingValue::Bool(false),
        },
    ] {
        assert!(actions.contains(&expected), "missing action {expected:?}");
    }

    eng.set_setting_slider_silent(CAT_DISPLAY, DISPLAY_ROW_NIGHT_TRIM, -2);
    assert!(matches!(
        eng.find_setting_row(SettingRowId::DisplayNightTrim)
            .map(|r| r.kind),
        Some(SettingKind::Slider { val: -2, .. })
    ));

    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        t + 0.12,
    );
    t = step_frames(eng, 20, 1.0 / 60.0, t + 0.12);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.02);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_cat_idx, 1);
}

#[test]
fn issue_31_capability_gated_oem_settings_trims_formatting_actions_focus_and_0ms_reverse() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0);
    let hello_default = make_base_hal_hello();
    let st_default = KodoVehicleState::from_hal_hello(&hello_default, 75, |_| 0, bcm_default_value);
    assert!(!st_default.has_any_eq());
    assert!(!st_default.has_any_vehicle());
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(st_default), t);
    assert_eq!(eng.settings_cats().len(), 4);
    assert!(eng.category_index(SettingCategoryId::Vehicle).is_none());
    assert_eq!(eng.settings_cats()[CAT_AUDIO].rows.len(), 2);
    assert!(
        eng.find_setting_row(SettingRowId::SystemAmplifier)
            .is_none()
    );

    assert_issue31_std_eq_trim(&mut eng, &hello_default, t);
    let sys_idx = assert_issue31_full_5tab_trim(&mut eng, hello_default, t);
    assert_issue31_semantic_actions_and_reverse(&mut eng, sys_idx, t);
}

fn assert_vehicle_settings_motion_and_ignition_interlocks(eng: &mut KodoEngine) {
    // 4. Parked + Ignition Run: both HUD & Chassis rows are interactive (0 badges).
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.1);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.1,
    );
    for key in [
        VehicleSettingKey::WalkAwayLock,
        VehicleSettingKey::HudHeight,
        VehicleSettingKey::DistanceUnitMiles,
    ] {
        assert_eq!(
            eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(key)),
            None
        );
    }

    // 5. Moving / Drive in Run: Chassis/Locks/Lighting show "Park Required", ADD HUD & Units stay interactive!
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 1.2);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        1.2,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    eng.handle_input(
        KodoInput::CommanderRotate(VehicleSettingsGroup::DoorLocks.index() as i8),
        1.22,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.24);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::DoorLocks.as_u8())
    );
    let dlm_row = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::VehicleSetting(VehicleSettingKey::DoorLockMode))
        .unwrap();
    eng.handle_input(KodoInput::CommanderRotate(dlm_row as i8), 1.3);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 250,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.4,
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(
            VehicleSettingKey::DoorLockMode
        )),
        Some("Park Required")
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(VehicleSettingKey::HudHeight)),
        None
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(
            VehicleSettingKey::DistanceUnitMiles
        )),
        None
    );
    let _ = eng.drain_actions();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.5);
    assert!(
        eng.drain_actions()
            .into_iter()
            .all(|a| !matches!(a, KodoAction::SetVehicleSetting { .. })),
        "Park Required must block SetVehicleSetting while driving"
    );

    // 6. Ignition Acc / Off: ALL Settings -> Vehicle rows show "Ignition Required"
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.6,
    );
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Acc), 1.6);
    for key in [
        VehicleSettingKey::HudHeight,
        VehicleSettingKey::DistanceUnitMiles,
        VehicleSettingKey::WalkAwayLock,
    ] {
        assert_eq!(
            eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(key)),
            Some("Ignition Required")
        );
    }
}

#[test]
fn wave29_all_31_vehicle_settings_roundtrip_door_lock_slicing_and_interlocks() {
    // 1. All 31 VEHICLE_BCM_UI_ORDER keys map to unique 0..31 slots & roundtrip cleanly
    let mut seen_slots = [false; VEHICLE_BCM_COUNT];
    let full_state = KodoVehicleState {
        bcm_verified: [true; VEHICLE_BCM_COUNT],
        ..Default::default()
    };
    for &key in &VEHICLE_BCM_UI_ORDER {
        let slot = vehicle_setting_key_slot(key).expect("every UI-ordered BCM key must have slot");
        assert!(slot < VEHICLE_BCM_COUNT);
        assert!(!seen_slots[slot], "duplicate BCM slot {slot} for {key:?}");
        seen_slots[slot] = true;

        let row = full_state.build_vehicle_setting_row(key);
        assert_eq!(row.id, SettingRowId::VehicleSetting(key));
        assert!(!row.label.as_str().is_empty(), "empty label for {key:?}");
        if let SettingKind::Cycle { options, .. } = row.kind {
            assert!(!options.is_empty(), "empty cycle options for {key:?}");
            for idx in 0..options.len() {
                let raw = vehicle_setting_cycle_to_value(key, idx)
                    .expect("cycle index must map to wire value");
                let mut check_st = full_state;
                check_st.bcm_values[slot] = match raw {
                    VehicleSettingValue::Bool(b) => i32::from(b),
                    VehicleSettingValue::Int(v) => v,
                };
                let rebuilt = check_st.build_vehicle_setting_row(key);
                if let SettingKind::Cycle {
                    idx: rebuilt_idx, ..
                } = rebuilt.kind
                {
                    assert_eq!(
                        rebuilt_idx, idx,
                        "cycle roundtrip mismatch for {key:?} idx={idx} raw={raw:?}"
                    );
                } else {
                    panic!("expected Cycle row for {key:?}");
                }
            }
        }
    }
    assert!(
        seen_slots.iter().all(|&b| b),
        "all 31 slots must be covered"
    );

    // 2. Dynamic DoorLockMode slicing: MT (max=2 -> 3 opts), AT5 (max=4 -> 5 opts), AT6 (max=5 -> 6 opts).
    let dlm_slot = vehicle_setting_key_slot(VehicleSettingKey::DoorLockMode).unwrap();
    for (max_val, expected_len) in [(2i8, 3), (4, 5), (5, 6)] {
        let mut st = full_state;
        st.bcm_max_values[dlm_slot] = max_val;
        st.bcm_values[dlm_slot] = 5;
        let row = st.build_vehicle_setting_row(VehicleSettingKey::DoorLockMode);
        match row.kind {
            SettingKind::Cycle { options, idx } => {
                assert_eq!(options.len(), expected_len, "DoorLockMode max={max_val}");
                assert!(idx < options.len());
            }
            other => panic!("expected Cycle for DoorLockMode, got {other:?}"),
        }
    }

    // 3. Rule 05 fail-closed: empty bench hides Settings -> Vehicle tab completely.
    let mut eng = wake_engine();
    assert_eq!(eng.category_index(SettingCategoryId::Vehicle), None);

    let veh_state = make_veh_state(&VEHICLE_BCM_UI_ORDER, true);
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(veh_state), 1.0);
    let veh_cat_idx = eng
        .category_index(SettingCategoryId::Vehicle)
        .expect("Vehicle tab must appear");
    assert_eq!(
        eng.settings_cats()[veh_cat_idx].rows.len(),
        VehicleSettingsGroup::COUNT
    );
    let grouped_total: usize = VehicleSettingsGroup::ALL
        .iter()
        .map(|&g| eng.vehicle_group_rows(g).len())
        .sum();
    assert_eq!(grouped_total + SYSTEM_BCM_UI_ORDER.len(), VEHICLE_BCM_COUNT);

    assert_vehicle_settings_motion_and_ignition_interlocks(&mut eng);
}

fn assert_grouped_settings_touch_and_echo(eng: &mut KodoEngine, all_state: KodoVehicleState) {
    use crate::layout::{
        HIT_SETTINGS_RAIL, SETTINGS_LIST_GROUP_SUBPAGE, SETTINGS_LIST_VEHICLE_GROUPS,
    };

    // 5. Full 31-key trim: touch tap opens group, suppressed rail/Up/Left/Right inside group,
    //    and live BCM echo updates row without losing focus/Adjust.
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(all_state), 1.3);
    assert!(eng.is_vehicle_group_mode());
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 1.32);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        1.34,
    );
    assert_eq!(eng.settings_list_layout(), SETTINGS_LIST_VEHICLE_GROUPS);
    assert_eq!(eng.active_settings_rows().len(), 5);

    let locks_y =
        SETTINGS_LIST_VEHICLE_GROUPS.row_top + 2.0 * SETTINGS_LIST_VEHICLE_GROUPS.row_pitch;
    tap_at(eng, 300.0, locks_y, 1.40, 1.42);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::DoorLocks.as_u8())
    );
    assert_eq!(eng.settings_list_layout(), SETTINGS_LIST_GROUP_SUBPAGE);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);

    let _ = eng.drain_actions().count();
    let row0_y = SETTINGS_LIST_GROUP_SUBPAGE.row_top;
    assert!(HIT_SETTINGS_RAIL.contains(300.0, row0_y));
    tap_at(eng, 300.0, row0_y, 1.45, 1.47);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::DoorLocks.as_u8())
    );
    assert!(eng.drain_actions().any(|a| matches!(
        a,
        KodoAction::SetVehicleSetting {
            key: VehicleSettingKey::WalkAwayLock,
            value: KodoSettingValue::Bool(true)
        }
    )));

    eng.handle_input(KodoInput::KeyPress(HardKey::Up), 1.50);
    eng.handle_input(KodoInput::KeyPress(HardKey::Left), 1.51);
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), 1.52);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::DoorLocks.as_u8())
    );
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);

    eng.handle_input(KodoInput::CommanderRotate(1), 1.55);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.56);
    assert_eq!(eng.frame().set_zone, SettingsZone::Adjust);
    let mut echoed = all_state;
    echoed.set_bcm_value(
        VehicleSettingKey::WalkAwayLock,
        &VehicleSettingValue::Bool(true),
    );
    echoed.set_bcm_value(
        VehicleSettingKey::DistanceUnitMiles,
        &VehicleSettingValue::Bool(false),
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(echoed), 1.58);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::DoorLocks.as_u8())
    );
    assert_eq!(eng.frame().set_zone, SettingsZone::Adjust);
    assert_eq!(eng.frame().set_row_idx, 1);
    assert!(matches!(
        eng.find_setting_row(SettingRowId::VehicleSetting(
            VehicleSettingKey::WalkAwayLock
        ))
        .map(|r| r.kind),
        Some(SettingKind::Toggle { on: true })
    ));
    assert!(matches!(
        eng.find_setting_row(SettingRowId::VehicleSetting(
            VehicleSettingKey::DistanceUnitMiles
        ))
        .map(|r| r.kind),
        Some(SettingKind::Cycle { idx: 0, .. })
    ));
}

fn assert_grouped_settings_dynamic_removals_and_back(
    eng: &mut KodoEngine,
    all_state: KodoVehicleState,
    sys_only: KodoVehicleState,
) {
    use crate::layout::{HIT_SUB_CARPLAY_STATUS, HIT_TOP_BACK_GROUP_TITLE};

    // Dynamic capability removals #1, #2, #3
    let without_locks = make_veh_state(
        &[
            VehicleSettingKey::HudActive,
            VehicleSettingKey::HighBeamControl,
        ],
        true,
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(without_locks), 1.60);
    assert_eq!(
        eng.nav_route(),
        NavRoute::Settings(SettingCategoryId::Vehicle)
    );
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);

    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(all_state), 1.65);
    eng.open_vehicle_settings_group(VehicleSettingsGroup::Lighting);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.66);
    assert_eq!(eng.frame().set_zone, SettingsZone::Adjust);
    let lighting_only = make_veh_state(VehicleSettingsGroup::Lighting.keys(), false);
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(lighting_only), 1.68);
    assert!(!eng.is_vehicle_group_mode());
    assert_eq!(
        eng.nav_route(),
        NavRoute::Settings(SettingCategoryId::Vehicle)
    );
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);

    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(all_state), 1.70);
    eng.open_vehicle_settings_group(VehicleSettingsGroup::ActiveDrivingDisplay);
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(sys_only), 1.72);
    assert!(eng.category_index(SettingCategoryId::Vehicle).is_none());
    assert_eq!(
        eng.nav_route(),
        NavRoute::Settings(SettingCategoryId::Audio)
    );
    assert_eq!(eng.frame().set_zone, SettingsZone::Rail);

    // Tapping `< <Group Name>` title label + CarPlay toggle roundtrip
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(all_state), 1.75);
    eng.open_vehicle_settings_group(VehicleSettingsGroup::Lighting);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::Lighting.as_u8())
    );
    tap_at(
        eng,
        HIT_TOP_BACK_GROUP_TITLE.x0 + 180.0,
        HIT_TOP_BACK_GROUP_TITLE.center().1,
        1.78,
        1.80,
    );
    assert_eq!(
        eng.nav_route(),
        NavRoute::Settings(SettingCategoryId::Vehicle)
    );
    assert_eq!(
        eng.frame().set_row_idx,
        VehicleSettingsGroup::Lighting.index()
    );

    eng.handle_input(KodoInput::CarPlayConnected(true), 1.85);
    eng.open_vehicle_settings_group(VehicleSettingsGroup::Lighting);
    eng.handle_input(KodoInput::CommanderRotate(8), 1.86);
    assert_eq!(eng.frame().set_row_idx, 8);
    let (cx, cy) = HIT_SUB_CARPLAY_STATUS.center();
    tap_at(eng, cx, cy, 1.88, 1.90);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    eng.handle_input(KodoInput::ToggleReturnFromCarPlay, 1.92);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert!(eng.frame().set_row_idx < eng.active_settings_rows().len());
}

fn assert_protocol_telemetry_helper_parity(eng: &mut KodoEngine) {
    use mzd_protocol::{
        EEM_VALID_CLUSTER_AVG, EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_TOTALS,
        EEM_VALID_IELOOP_WARN, EEM_VALID_UNITS, EnergyEconomyEvent, MAINT_VALID_OIL_DTR_PCT,
        MaintenanceAction, MaintenanceEvent,
    };

    let eco = EnergyEconomyEvent {
        valid_mask: EEM_VALID_CLUSTER_AVG
            | EEM_VALID_UNITS
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS
            | EEM_VALID_IELOOP_WARN,
        cluster_avg_fuel_raw: 749,
        dist_unit_cfg: 1,
        fuel_unit_cfg: 2,
        cap_charge_bar_lvl: 5,
        cap_soc_pct_warn: 82,
        regen_power_iel_raw: 1_500,
        elec_load_iel_raw: 340,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(eco), 2.0);
    let tel = eng.vehicle_telemetry();
    assert_eq!(tel.cap_charge_bars(), eco.cap_charge_bars());
    assert_eq!(tel.cap_soc_raw_valid(), eco.cap_soc_pct());
    assert_eq!(tel.regen_watts(), eco.regen_watts());
    assert_eq!(tel.elec_load_watts(), eco.elec_load_watts());
    assert_eq!(
        tel.cluster_avg_in_unit(FuelEconomyUnit::MpgUs),
        eco.cluster_avg_fuel_us_mpg_x10()
            .map(|v| f32::from(v) * 0.1)
    );
    assert_eq!(
        tel.cluster_avg_in_unit(FuelEconomyUnit::KmPerL),
        eco.cluster_avg_fuel_km_per_l_x10()
            .map(|v| f32::from(v) * 0.1)
    );
    let maint = MaintenanceEvent {
        valid_mask: MAINT_VALID_OIL_DTR_PCT,
        oil_deterioration_pct: 64,
        ..MaintenanceEvent::default()
    };
    eng.handle_input(KodoInput::MaintenanceUpdated(maint), 2.02);
    assert_eq!(eng.vehicle_telemetry().oil_life_pct(), maint.oil_life_pct());
    assert_eq!(
        encode_mazda_maint_period_days(Some(45)),
        MaintenanceAction::encode_scheduled_period_days(Some(45))
    );
    assert_eq!(
        VehicleSettingKey::AutoRelockTimeSec.discrete_values(),
        Some(&[30, 60, 90][..])
    );
}

#[test]
fn wave32b_oem_grouped_vehicle_settings_system_units_bypass_and_dynamic_resilience() {
    // 1. Exact 1:1 partition of all 31 typed VehicleSettingKey entries across 5 Vehicle groups (28) + System (3)
    let mut seen = [false; VEHICLE_BCM_COUNT];
    let mut total_count = 0usize;
    for group in VehicleSettingsGroup::ALL {
        assert_eq!(VehicleSettingsGroup::from_u8(group.as_u8()), Some(group));
        for &key in group.keys() {
            assert_eq!(VehicleSettingsGroup::for_key(key), Some(group));
            let slot = vehicle_setting_key_slot(key).expect("typed key slot");
            assert!(!seen[slot], "duplicate VehicleSettingsGroup key {key:?}");
            seen[slot] = true;
            total_count += 1;
        }
    }
    for &key in &SYSTEM_BCM_UI_ORDER {
        assert_eq!(VehicleSettingsGroup::for_key(key), None);
        let slot = vehicle_setting_key_slot(key).expect("system bcm key slot");
        assert!(!seen[slot], "duplicate SYSTEM_BCM_UI_ORDER key {key:?}");
        seen[slot] = true;
        total_count += 1;
    }
    assert_eq!(total_count, VEHICLE_BCM_COUNT);
    assert!(seen.iter().all(|&b| b));

    // 2. System-only regional keys MUST NOT create an empty Vehicle tab
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    let sys_only = make_veh_state(&SYSTEM_BCM_UI_ORDER, false);
    assert!(!sys_only.has_any_vehicle());
    assert!(sys_only.has_any_system_vehicle_units());
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(sys_only), 1.0);
    assert_eq!(eng.settings_cats().len(), 4);
    assert!(eng.category_index(SettingCategoryId::Vehicle).is_none());
    let sys_idx = eng.category_index(SettingCategoryId::System).unwrap();
    assert_eq!(
        eng.settings_cats()[sys_idx].rows[0].id,
        SettingRowId::VehicleSetting(VehicleSettingKey::DistanceUnitMiles)
    );
    assert_eq!(
        eng.settings_cats()[sys_idx].rows[1].id,
        SettingRowId::VehicleSetting(VehicleSettingKey::TempUnitFahrenheit)
    );
    assert_eq!(
        eng.settings_cats()[sys_idx].rows[2].id,
        SettingRowId::VehicleSetting(VehicleSettingKey::FuelTripASync)
    );
    assert_eq!(
        eng.settings_cats()[sys_idx].rows[2].label_str(),
        "Sync Avg Fuel & Trip A"
    );

    // 3. Smart single-group bypass: only Door Locks live -> 5 tabs, Vehicle shows Door Locks rows directly!
    let locks_only = make_veh_state(VehicleSettingsGroup::DoorLocks.keys(), false);
    assert!(locks_only.has_any_vehicle());
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(locks_only), 1.1);
    assert!(!eng.is_vehicle_group_mode());
    let v_idx = eng.category_index(SettingCategoryId::Vehicle).unwrap();
    assert_eq!(
        eng.settings_cats()[v_idx].rows.len(),
        VehicleSettingsGroup::DoorLocks.keys().len()
    );
    assert_eq!(
        eng.settings_cats()[v_idx].rows[0].id,
        SettingRowId::VehicleSetting(VehicleSettingKey::WalkAwayLock)
    );
    for group in VehicleSettingsGroup::ALL {
        assert!(eng.vehicle_group_rows(group).is_empty());
    }

    // 4. Empty-group auto-hide: 2 non-empty groups (ADD + Door Locks) -> shows ONLY those 2 group rows!
    let two_groups = make_veh_state(
        &[
            VehicleSettingKey::HudHeight,
            VehicleSettingKey::WalkAwayLock,
            VehicleSettingKey::DoorLockMode,
        ],
        true,
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(two_groups), 1.2);
    assert!(eng.is_vehicle_group_mode());
    let v_idx = eng.category_index(SettingCategoryId::Vehicle).unwrap();
    let group_ids: Vec<SettingRowId> = eng.settings_cats()[v_idx]
        .rows
        .iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        group_ids,
        vec![
            SettingRowId::VehicleGroup(VehicleSettingsGroup::ActiveDrivingDisplay),
            SettingRowId::VehicleGroup(VehicleSettingsGroup::DoorLocks),
        ]
    );
    assert_eq!(
        eng.vehicle_group_rows(VehicleSettingsGroup::ActiveDrivingDisplay)
            .len(),
        2
    );

    let all_state = make_veh_state(&VEHICLE_BCM_UI_ORDER, true);
    assert_grouped_settings_touch_and_echo(&mut eng, all_state);
    assert_grouped_settings_dynamic_removals_and_back(&mut eng, all_state, sys_only);
    assert_protocol_telemetry_helper_parity(&mut eng);
}

#[test]
fn hud_auto_brightness_mutual_exclusion_order_badges_notices_and_adjust_exit() {
    use mzd_protocol::{IgnitionState, VehicleGear};

    // 1. Canonical Active Driving Display order places Auto Brightness directly above Brightness & Calibration.
    assert_eq!(
        VehicleSettingsGroup::ActiveDrivingDisplay.keys(),
        &[
            VehicleSettingKey::HudActive,
            VehicleSettingKey::HudHeight,
            VehicleSettingKey::HudAutoBrightness,
            VehicleSettingKey::HudBrightness,
            VehicleSettingKey::HudCalibration,
            VehicleSettingKey::HudTilt,
        ]
    );

    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0);
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), t);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        t,
    );

    let mut st = KodoVehicleState {
        hud_verified: true,
        ..Default::default()
    };
    for &k in VehicleSettingsGroup::ActiveDrivingDisplay.keys() {
        st.bcm_verified[vehicle_setting_key_slot(k).unwrap()] = true;
    }
    // Auto Brightness ON: manual brightness locked ("Auto"), calibration interactive (None).
    st.set_bcm_value(
        VehicleSettingKey::HudAutoBrightness,
        &VehicleSettingValue::Bool(true),
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(st), t + 0.02);

    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(
            VehicleSettingKey::HudBrightness
        )),
        Some("Auto")
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleHudBrightnessPercent),
        Some("Auto")
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(
            VehicleSettingKey::HudCalibration
        )),
        None
    );

    // Attempting to push/adjust disabled HUD Brightness shows clear notice & emits zero action.
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.04);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        t + 0.04,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.05);
    let bright_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::VehicleSetting(VehicleSettingKey::HudBrightness))
        .unwrap();
    eng.handle_input(KodoInput::CommanderRotate(bright_idx as i8), t + 0.06);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Turn off HUD Auto Brightness to adjust manually"
    );
    assert!(eng.drain_actions().next().is_none());

    // Toggle Auto Brightness OFF -> Brightness unlocks, Calibration locks ("Manual").
    let auto_idx = eng
        .active_settings_rows()
        .iter()
        .position(|r| r.id == SettingRowId::VehicleSetting(VehicleSettingKey::HudAutoBrightness))
        .unwrap();
    eng.set_row_toggle_in(
        super::settings::SettingsRowTarget::Category(eng.frame().set_cat_idx),
        auto_idx,
        false,
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(
            VehicleSettingKey::HudBrightness
        )),
        None
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleHudBrightnessPercent),
        None
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::VehicleSetting(
            VehicleSettingKey::HudCalibration
        )),
        Some("Manual")
    );

    // Enter Adjust on HUD Brightness while Manual; if BCM flips Auto back ON, Adjust auto-exits!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert_eq!(eng.frame().set_zone, SettingsZone::Adjust);
    st.set_bcm_value(
        VehicleSettingKey::HudAutoBrightness,
        &VehicleSettingValue::Bool(true),
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(st), t + 0.12);
    assert_eq!(
        eng.frame().set_zone,
        SettingsZone::Pane,
        "enabling HUD Auto Brightness while adjusting manual brightness must auto-exit Adjust"
    );
}

#[test]
fn os_version_label_formats_release_tag_and_initializes_system_row() {
    assert_eq!(
        format_os_version_label("2.0.0-rc7").as_str(),
        "v2.0.0-rc7 · i.MX6Q"
    );
    assert_eq!(
        format_os_version_label("v2.0.0-rc7").as_str(),
        "v2.0.0-rc7 · i.MX6Q"
    );
    let fallback = format!("v{} · i.MX6Q", env!("CARGO_PKG_VERSION"));
    assert_eq!(format_os_version_label("").as_str(), fallback.as_str());

    let mut eng = KodoEngine::new_live();
    let expected = format_os_version_label(build_os_version());
    assert!(matches!(
        eng.find_setting_row(SettingRowId::SystemOsVersion).map(|r| r.kind),
        Some(SettingKind::Info { val }) if val.as_str() == expected.as_str()
    ));
    eng.set_os_version("v2.0.0-rc7 · i.MX6Q");
    assert!(matches!(
        eng.find_setting_row(SettingRowId::SystemOsVersion).map(|r| r.kind),
        Some(SettingKind::Info { val }) if val.as_str() == "v2.0.0-rc7 · i.MX6Q"
    ));
}

fn auto_screen_off_idx(eng: &KodoEngine) -> usize {
    match eng
        .find_setting_row(SettingRowId::DisplayAutoScreenOff)
        .map(|r| r.kind)
    {
        Some(SettingKind::Cycle { idx, .. }) => idx,
        other => panic!("expected Cycle for DisplayAutoScreenOff, got {other:?}"),
    }
}

fn wake_for_nav_on(eng: &KodoEngine) -> bool {
    match eng
        .find_setting_row(SettingRowId::DisplayWakeForNav)
        .map(|r| r.kind)
    {
        Some(SettingKind::Toggle { on }) => on,
        other => panic!("expected Toggle for DisplayWakeForNav, got {other:?}"),
    }
}

fn open_display_settings_pane(eng: &mut KodoEngine, start_t: f64) -> f64 {
    let mut t = start_t;
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        t + 0.02,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    t = step_frames(eng, 30, 1.0 / 60.0, t + 0.04);
    let _ = eng.drain_actions().count();
    t
}

#[test]
fn auto_screen_off_commander_confirm_and_wake_for_nav_pairing() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0);
    t = open_display_settings_pane(&mut eng, t);

    // 1. Default state: Auto Screen-Off is Off (idx=0) -> Wake for Nav disabled with "Auto Off".
    assert_eq!(auto_screen_off_idx(&eng), 0);
    assert!(wake_for_nav_on(&eng));
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DisplayWakeForNav),
        Some("Auto Off")
    );

    // Commander Push and Touch Tap on disabled Wake for Nav emit 0 actions & show calm notice.
    eng.handle_input(KodoInput::CommanderRotate(3), t + 0.02);
    t = step_frames(&mut eng, 10, 1.0 / 60.0, t + 0.02);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    assert!(wake_for_nav_on(&eng));
    assert!(eng.drain_actions().next().is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Enable Auto Screen-Off first"
    );
    let wake_y = settings_row_screen_y(
        eng.active_settings_rows(),
        DISPLAY_ROW_WAKE_FOR_NAV,
        None,
        0.0,
        eng.frame().set_scroll_y,
    );
    tap_at(&mut eng, 400.0, wake_y, t + 0.04, t + 0.08);
    assert!(wake_for_nav_on(&eng));
    assert!(eng.drain_actions().next().is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Enable Auto Screen-Off first"
    );

    // 2. Commander Adjust Off -> 15 sec opens AutoScreenOffInfo without mutating or emitting,
    //    and exits SettingsZone::Adjust -> Pane; Back dismisses without leaving Settings.
    eng.handle_input(KodoInput::CommanderRotate(-1), t + 0.10);
    assert_eq!(eng.frame().set_row_idx, DISPLAY_ROW_AUTO_SCREEN_OFF);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert_eq!(eng.frame().set_zone, SettingsZone::Adjust);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.14);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { pending_idx: 1 })
    );
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    assert_eq!(auto_screen_off_idx(&eng), 0);
    assert!(eng.drain_actions().next().is_none());

    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.16);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(auto_screen_off_idx(&eng), 0);

    // 3. Reverse-wrap Off -> 2 min (pending_idx=4) -> Enable commits & unlocks Wake for Nav.
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.18);
    eng.handle_input(KodoInput::CommanderRotate(-1), t + 0.20);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { pending_idx: 4 })
    );
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.22);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.24);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(auto_screen_off_idx(&eng), 4);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SettingChanged {
            cat_idx: CAT_DISPLAY,
            row_idx: DISPLAY_ROW_AUTO_SCREEN_OFF,
            value: 4,
        }]
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DisplayWakeForNav),
        None
    );

    // Toggle Wake for Nav OFF while enabled -> emits SettingChanged cleanly.
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.26);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.28);
    assert!(!wake_for_nav_on(&eng));
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SettingChanged {
            cat_idx: CAT_DISPLAY,
            row_idx: DISPLAY_ROW_WAKE_FOR_NAV,
            value: 0,
        }]
    );
}

#[test]
fn auto_screen_off_touch_confirm_cancel_enable_and_direct_cycling() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0);
    t = open_display_settings_pane(&mut eng, t);
    let auto_y = settings_row_screen_y(
        eng.active_settings_rows(),
        DISPLAY_ROW_AUTO_SCREEN_OFF,
        None,
        0.0,
        eng.frame().set_scroll_y,
    );
    let cancel_y = crate::layout::confirm_action_y(2, 0);
    let enable_y = crate::layout::confirm_action_y(2, 1);

    // 1. Touch tap Off -> 15 sec opens modal; tap Cancel keeps Off & emits 0 actions.
    tap_at(&mut eng, 400.0, auto_y, t + 0.02, t + 0.06);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { pending_idx: 1 })
    );
    tap_at(&mut eng, 560.0, cancel_y, t + 0.10, t + 0.14);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(auto_screen_off_idx(&eng), 0);
    assert!(eng.drain_actions().next().is_none());

    // 2. Re-open & tap Enable commits 15 sec and unlocks Wake for Nav.
    tap_at(&mut eng, 400.0, auto_y, t + 0.18, t + 0.22);
    tap_at(&mut eng, 560.0, enable_y, t + 0.26, t + 0.30);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(auto_screen_off_idx(&eng), 1);
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DisplayWakeForNav),
        None
    );

    // Toggle Wake for Nav off via touch, then cycle 15s -> 30s -> 60s -> 2m -> Off with 0 modal.
    let wake_y = settings_row_screen_y(
        eng.active_settings_rows(),
        DISPLAY_ROW_WAKE_FOR_NAV,
        None,
        0.0,
        eng.frame().set_scroll_y,
    );
    tap_at(&mut eng, 400.0, wake_y, t + 0.34, t + 0.38);
    assert!(!wake_for_nav_on(&eng));
    let _ = eng.drain_actions().count();

    for expected in [2usize, 3, 4, 0] {
        t += 0.10;
        tap_at(&mut eng, 400.0, auto_y, t + 0.34, t + 0.38);
        assert_eq!(eng.frame().confirm.active, None);
        assert_eq!(auto_screen_off_idx(&eng), expected);
    }

    // Returning to Off re-disables Wake for Nav while preserving stored `false` state across On.
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DisplayWakeForNav),
        Some("Auto Off")
    );
    assert!(!wake_for_nav_on(&eng));
    tap_at(&mut eng, 400.0, auto_y, t + 0.50, t + 0.54);
    tap_at(&mut eng, 560.0, enable_y, t + 0.58, t + 0.62);
    assert_eq!(auto_screen_off_idx(&eng), 1);
    assert!(!wake_for_nav_on(&eng));
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DisplayWakeForNav),
        None
    );
}

#[test]
fn auto_screen_off_modal_udp_silent_reverse_critical_warning_and_screen_departure() {
    use mzd_protocol::{
        VehicleWarningsEvent, WARN_COOLANT_TEMP_HIGH, WARN_OIL_PRESSURE, WARN_SRC_0143,
        WARN_SRC_0157,
    };

    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0);
    t = open_display_settings_pane(&mut eng, t);

    let auto_y = settings_row_screen_y(
        eng.active_settings_rows(),
        DISPLAY_ROW_AUTO_SCREEN_OFF,
        None,
        0.0,
        eng.frame().set_scroll_y,
    );

    // 1. Reverse preempts AutoScreenOffInfo at 0 ms and leaves Auto Screen-Off at Off.
    tap_at(&mut eng, 400.0, auto_y, t + 0.02, t + 0.06);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { pending_idx: 1 })
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.08);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(eng.frame().confirm.visual, None);
    assert_eq!(auto_screen_off_idx(&eng), 0);
    assert!(eng.drain_actions().next().is_none());
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.12);
    assert_eq!(eng.frame().screen, Screen::Settings);

    // 2. Silent UDP update applies directly without popping a modal AND dismisses any stale modal.
    tap_at(&mut eng, 400.0, auto_y, t + 0.16, t + 0.20);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { pending_idx: 1 })
    );
    eng.set_setting_cycle_silent(CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF, 2);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(auto_screen_off_idx(&eng), 2);
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::DisplayWakeForNav),
        None
    );
    assert!(eng.drain_actions().next().is_none());

    // 3. CriticalWarning pauses & restores AutoScreenOffInfo on OK; Details navigates to Vehicle
    //    without leaking AutoScreenOffInfo onto Vehicle.
    eng.set_setting_cycle_silent(CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF, 0);
    tap_at(&mut eng, 400.0, auto_y, t + 0.24, t + 0.28);
    let crit_oil = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157,
        warning_bits_lo: WARN_OIL_PRESSURE,
        ..Default::default()
    };
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), t + 0.30);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning { .. })
    ));
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.32); // OK
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { pending_idx: 1 })
    );

    // Top-left `<` touch dismisses modal cleanly while staying on Settings.
    tap_at(&mut eng, 28.0, 28.0, t + 0.36, t + 0.40);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(eng.frame().screen, Screen::Settings);

    // CriticalWarning -> Details clears paused AutoScreenOffInfo and navigates to Vehicle cleanly.
    tap_at(&mut eng, 400.0, auto_y, t + 0.44, t + 0.48);
    let crit_coolant = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
        warning_bits_lo: WARN_OIL_PRESSURE | WARN_COOLANT_TEMP_HIGH,
        ..Default::default()
    };
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_coolant), t + 0.50);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning { .. })
    ));
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.52); // Details
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.54);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().confirm.active, None);

    // 4. Leaving Settings programmatically dismisses AutoScreenOffInfo so it never floats over Home.
    t = open_display_settings_pane(&mut eng, t + 0.58);
    tap_at(&mut eng, 400.0, auto_y, t + 0.02, t + 0.06);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { .. })
    ));
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.08);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().confirm.active, None);
}

#[test]
fn safety_m2_base_trim_hides_all_safety_rows_and_group() {
    let mut eng = wake_engine();
    let locks_only = make_veh_state(&[VehicleSettingKey::WalkAwayLock], false);
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(locks_only), 1.0);
    assert!(
        eng.vehicle_group_rows(VehicleSettingsGroup::Safety)
            .is_empty()
    );
    for &key in VehicleSettingsGroup::Safety.keys() {
        assert!(
            eng.find_setting_row(SettingRowId::VehicleSetting(key))
                .is_none(),
            "base trim must never expose unadvertised safety key {key:?}"
        );
    }
}

#[test]
fn safety_m2_na_gt_trim_radar_2step_and_ldws_na_bounds_roundtrip() {
    let na_hello = HalHello {
        region: VehicleRegion::NorthAmerica,
        audio_eq: Vec::new(),
        vehicle_settings: vec![
            VehicleSettingKey::SbsEnabled.verified_descriptor(true),
            VehicleSettingKey::SbsWarningDistance.verified_descriptor_with_bounds(true, 0, 1),
            VehicleSettingKey::DrssEnabled.verified_descriptor(true),
            VehicleSettingKey::DrssWarningDistance.verified_descriptor_with_bounds(true, 0, 2),
            VehicleSettingKey::SbsVolume.verified_descriptor_with_bounds(true, 0, 2),
            VehicleSettingKey::ScbsEnabled.verified_descriptor(true),
            VehicleSettingKey::LdwsTiming.verified_descriptor_with_bounds(true, 1, 2),
            VehicleSettingKey::LdwsWarningSensitivity.verified_descriptor_with_bounds(true, 0, 2),
            VehicleSettingKey::WalkAwayLock.verified_descriptor(true),
        ],
        ..make_base_hal_hello()
    };
    let st = KodoVehicleState::from_hal_hello(&na_hello, 60, |_| 0, bcm_default_value);
    assert_eq!(st.ldws_sens_mode, LdwsSensitivityMode::TwoStepNoMedium);

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(st), 1.0);
    let safety_rows = eng.vehicle_group_rows(VehicleSettingsGroup::Safety);
    let labels: Vec<&str> = safety_rows.iter().map(|r| r.label_str()).collect();
    assert_eq!(
        labels,
        vec![
            "Smart Brake (SBS)",
            "City Brake (SCBS)",
            "SBS Distance",
            "SBS Volume",
            "DRSS",
            "DRSS Distance",
            "LDWS Timing",
            "LDWS Sensitivity",
        ]
    );

    // Verify exact NA option sets: radar 2-step Far/Near, NA 2-step Before Line/At Line, NA Often/Rare.
    let sbs_dist_row = eng
        .find_setting_row(SettingRowId::VehicleSetting(
            VehicleSettingKey::SbsWarningDistance,
        ))
        .unwrap();
    assert!(matches!(
        sbs_dist_row.kind,
        SettingKind::Cycle { options, idx: 0 } if options == ["Far", "Near"]
    ));
    let ldws_timing_row = eng
        .find_setting_row(SettingRowId::VehicleSetting(VehicleSettingKey::LdwsTiming))
        .unwrap();
    assert!(matches!(
        ldws_timing_row.kind,
        SettingKind::Cycle { options, idx: 1 } if options == ["Before Line", "At Line"]
    ));
    let ldws_sens_row = eng
        .find_setting_row(SettingRowId::VehicleSetting(
            VehicleSettingKey::LdwsWarningSensitivity,
        ))
        .unwrap();
    assert!(matches!(
        ldws_sens_row.kind,
        SettingKind::Cycle { options, idx: 1 } if options == ["Often", "Rare"]
    ));

    // Round-trip cycles through set_row_cycle_in -> KodoAction::SetVehicleSetting wire values.
    let target = super::settings::SettingsRowTarget::VehicleGroup(VehicleSettingsGroup::Safety);
    let _ = eng.drain_actions().count();
    let idx_of = |e: &KodoEngine, k: VehicleSettingKey| {
        e.vehicle_group_rows(VehicleSettingsGroup::Safety)
            .iter()
            .position(|r| r.id == SettingRowId::VehicleSetting(k))
            .unwrap()
    };

    // Radar SbsWarningDistance: 0 -> 1 ("Near", wire Int(1)); never emits Int(2).
    let sbs_d = idx_of(&eng, VehicleSettingKey::SbsWarningDistance);
    eng.set_row_cycle_in(target, sbs_d, 1);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::SetVehicleSetting {
            key: VehicleSettingKey::SbsWarningDistance,
            value: KodoSettingValue::Int(1),
        }]
    );

    // NA LdwsTiming: cycle idx 0 -> wire Int(1) ("Before Line"), idx 1 -> wire Int(2) ("At Line").
    let ldws_t = idx_of(&eng, VehicleSettingKey::LdwsTiming);
    eng.set_row_cycle_in(target, ldws_t, 0);
    eng.set_row_cycle_in(target, ldws_t, 1);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::LdwsTiming,
                value: KodoSettingValue::Int(1),
            },
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::LdwsTiming,
                value: KodoSettingValue::Int(2),
            },
        ]
    );

    // NA LdwsWarningSensitivity: cycle idx 0 -> wire Int(0) ("Often"), idx 1 -> wire Int(2) ("Rare").
    // Never emits Int(1) ("Medium")!
    let ldws_s = idx_of(&eng, VehicleSettingKey::LdwsWarningSensitivity);
    eng.set_row_cycle_in(target, ldws_s, 0);
    eng.set_row_cycle_in(target, ldws_s, 1);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::LdwsWarningSensitivity,
                value: KodoSettingValue::Int(0),
            },
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::LdwsWarningSensitivity,
                value: KodoSettingValue::Int(2),
            },
        ]
    );
}

#[test]
fn safety_m2_facelift_eu_camera_scbs_and_eu_ldws_full_ranges() {
    // Facelift EU camera SCBS (SbsEnabled absent, SbsWarningDistance 0..=2) + EU LDWS (0..=3, 0..=2).
    // Even if HalHello.region is NorthAmerica, live CAN BF01 LdwsTiming min_value == 0 selects 3-step!
    let eu_hello = HalHello {
        region: VehicleRegion::NorthAmerica,
        audio_eq: Vec::new(),
        vehicle_settings: vec![
            VehicleSettingKey::ScbsEnabled.verified_descriptor(true),
            VehicleSettingKey::SbsWarningDistance.verified_descriptor_with_bounds(true, 0, 2),
            VehicleSettingKey::SbsVolume.verified_descriptor_with_bounds(true, 0, 2),
            VehicleSettingKey::DrssEnabled.verified_descriptor(true),
            VehicleSettingKey::DrssWarningDistance.verified_descriptor_with_bounds(true, 0, 2),
            VehicleSettingKey::LdwsTiming.verified_descriptor_with_bounds(true, 0, 3),
            VehicleSettingKey::LdwsWarningSensitivity.verified_descriptor_with_bounds(true, 0, 2),
            VehicleSettingKey::WalkAwayLock.verified_descriptor(true),
        ],
        ..make_base_hal_hello()
    };
    let st = KodoVehicleState::from_hal_hello(&eu_hello, 60, |_| 0, bcm_default_value);
    assert_eq!(st.ldws_sens_mode, LdwsSensitivityMode::ThreeStep);
    assert!(!st.bcm_verified[vehicle_setting_key_slot(VehicleSettingKey::SbsEnabled).unwrap()]);

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(st), 1.0);
    assert!(
        eng.find_setting_row(SettingRowId::VehicleSetting(VehicleSettingKey::SbsEnabled))
            .is_none()
    );

    let sbs_dist = eng
        .find_setting_row(SettingRowId::VehicleSetting(
            VehicleSettingKey::SbsWarningDistance,
        ))
        .unwrap();
    assert!(matches!(
        sbs_dist.kind,
        SettingKind::Cycle { options, idx: 0 } if options == ["Far", "Medium", "Near"]
    ));
    let ldws_timing = eng
        .find_setting_row(SettingRowId::VehicleSetting(VehicleSettingKey::LdwsTiming))
        .unwrap();
    assert!(matches!(
        ldws_timing.kind,
        SettingKind::Cycle { options, idx: 2 }
            if options == ["Adaptive", "Before Line", "At Line", "After Line"]
    ));
    let ldws_sens = eng
        .find_setting_row(SettingRowId::VehicleSetting(
            VehicleSettingKey::LdwsWarningSensitivity,
        ))
        .unwrap();
    assert!(matches!(
        ldws_sens.kind,
        SettingKind::Cycle { options, idx: 2 } if options == ["Often", "Medium", "Rare"]
    ));

    let target = super::settings::SettingsRowTarget::VehicleGroup(VehicleSettingsGroup::Safety);
    let _ = eng.drain_actions().count();
    let idx_of = |e: &KodoEngine, k: VehicleSettingKey| {
        e.vehicle_group_rows(VehicleSettingsGroup::Safety)
            .iter()
            .position(|r| r.id == SettingRowId::VehicleSetting(k))
            .unwrap()
    };

    // Camera SbsWarningDistance 0 -> 2 ("Near"), EU LdwsTiming -> 0 ("Adaptive") & 3 ("After Line"),
    // EU LdwsWarningSensitivity -> 1 ("Medium") all emit exact wire values!
    eng.set_row_cycle_in(
        target,
        idx_of(&eng, VehicleSettingKey::SbsWarningDistance),
        2,
    );
    eng.set_row_cycle_in(target, idx_of(&eng, VehicleSettingKey::LdwsTiming), 0);
    eng.set_row_cycle_in(target, idx_of(&eng, VehicleSettingKey::LdwsTiming), 3);
    eng.set_row_cycle_in(
        target,
        idx_of(&eng, VehicleSettingKey::LdwsWarningSensitivity),
        1,
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::SbsWarningDistance,
                value: KodoSettingValue::Int(2),
            },
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::LdwsTiming,
                value: KodoSettingValue::Int(0),
            },
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::LdwsTiming,
                value: KodoSettingValue::Int(3),
            },
            KodoAction::SetVehicleSetting {
                key: VehicleSettingKey::LdwsWarningSensitivity,
                value: KodoSettingValue::Int(1),
            },
        ]
    );
}
