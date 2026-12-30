use super::*;

fn make_fully_equipped_engine(with_carplay_live: bool) -> (KodoEngine, f64) {
    use mzd_protocol::{
        CapabilitySupport, EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent, GuestStorageBacking,
        GuestStorageInfo, HalHello, IgnitionState, VehicleGear, VehicleRegion,
    };

    let mut base = wake_engine();
    base.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    base.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    if with_carplay_live {
        base.handle_input(KodoInput::CarPlayConnected(true), 1.0);
        base.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    }
    base.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP,
            regen_type: 2,
            ..EnergyEconomyEvent::default()
        }),
        1.0,
    );
    let hello = HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: true,
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: true,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: VEHICLE_BCM_UI_ORDER
            .iter()
            .fold(0u32, |acc, &k| acc | k.mask_bit()),
        audio_eq: Vec::new(),
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .map(|&k| k.verified_descriptor(true))
            .collect(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };
    let veh_st = KodoVehicleState::from_hal_hello(
        &hello,
        if with_carplay_live { 65 } else { 60 },
        |_| 0,
        |k| {
            if with_carplay_live && k.is_bool() {
                VehicleSettingValue::Bool(vehicle_setting_default_i32(k) != 0)
            } else {
                VehicleSettingValue::Int(vehicle_setting_default_i32(k))
            }
        },
    );
    base.handle_input(KodoInput::VehicleCapabilitiesUpdated(veh_st), 1.0);
    base.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", with_carplay_live, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    base.handle_input(
        KodoInput::MapPackChanged {
            loaded: true,
            region: StackStr::from_str_trunc("Wisconsin"),
            center_lat: 43.0747,
            center_lon: -89.3842,
        },
        1.0,
    );
    base.handle_input(
        KodoInput::MapGpsFix {
            lat_deg: 43.0747,
            lon_deg: -89.3842,
            heading_deg: 90.0,
            speed_mps: 0.0,
        },
        1.0,
    );
    let t = step_frames(&mut base, 20, 1.0 / 60.0, 1.0);
    (base, t)
}

/// Clones `eng` into A and B, runs `HardKey::Back` on A and `TouchDown + TouchUp` inside the
/// active top-left `<` back hit target on B, and asserts 100% bit-exact equivalence across
/// NavStack, screen, focus zones, editing flags, overlays, and emitted actions.
fn assert_back_equiv(eng: &KodoEngine, label: &str, ts: f64) -> KodoEngine {
    use crate::layout::{HIT_TOP_BACK, top_back_hit_rect};

    let mut a = eng.clone();
    let mut b = eng.clone();
    let _ = a.drain_actions().count();
    let _ = b.drain_actions().count();

    let rect = top_back_hit_rect(eng.frame().screen).unwrap_or(HIT_TOP_BACK);
    let (bx, by) = rect.center();

    a.handle_input(KodoInput::KeyPress(HardKey::Back), ts);
    tap_at(&mut b, bx, by, ts, ts + 0.02);

    let acts_a: Vec<_> = a.drain_actions().collect();
    let acts_b: Vec<_> = b.drain_actions().collect();
    let fa = a.frame();
    let fb = b.frame();
    assert_eq!(a.nav_stack(), b.nav_stack(), "[{label}] NavStack diverged");
    assert_eq!(
        (
            fa.nav_route,
            fa.nav_depth,
            fa.screen,
            fa.prev_screen,
            fa.home_idx
        ),
        (
            fb.nav_route,
            fb.nav_depth,
            fb.screen,
            fb.prev_screen,
            fb.home_idx
        ),
        "[{label}] route/screen/home_idx diverged"
    );
    assert_eq!(
        (
            fa.set_zone,
            fa.set_cat_idx,
            fa.set_row_idx,
            fa.expanded_phone_idx
        ),
        (
            fb.set_zone,
            fb.set_cat_idx,
            fb.set_row_idx,
            fb.expanded_phone_idx
        ),
        "[{label}] settings state diverged"
    );
    assert_eq!(
        (
            fa.vehicle.tab,
            fa.vehicle.zone,
            fa.vehicle.maint_editing,
            fa.vehicle.maint_adjusting
        ),
        (
            fb.vehicle.tab,
            fb.vehicle.zone,
            fb.vehicle.maint_editing,
            fb.vehicle.maint_adjusting
        ),
        "[{label}] vehicle state diverged"
    );
    assert_eq!(
        (
            fa.map.panned,
            fa.audio.fm_mode,
            fa.pairing.standby_mode,
            fa.pairing.session.is_active(),
            fa.confirm.active
        ),
        (
            fb.map.panned,
            fb.audio.fm_mode,
            fb.pairing.standby_mode,
            fb.pairing.session.is_active(),
            fb.confirm.active
        ),
        "[{label}] media/maps/pairing/confirm diverged"
    );
    assert_eq!(
        acts_a, acts_b,
        "[{label}] emitted KodoActions diverged between HardKey::Back and top-left '<' touch"
    );
    a
}

fn assert_back_equiv_fm_and_maps(base: &KodoEngine, t: f64) {
    // 1. FM Radio: FineTune -> Presets -> Home, plus USB Audio -> Home
    let mut e = base.clone();
    e.handle_input(KodoInput::GoScreen(Screen::Fm), t);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(e.frame().audio.fm_mode, FmMode::FineTune);
    let e = assert_back_equiv(&e, "Fm/FineTune", t + 0.1);
    assert_eq!(e.frame().screen, Screen::Fm);
    assert_eq!(e.frame().audio.fm_mode, FmMode::Presets);
    let e = assert_back_equiv(&e, "Fm/Presets", t + 0.2);
    assert_eq!(e.frame().screen, Screen::Home);
    assert_eq!(e.nav_route(), NavRoute::Home);

    let mut e_usb = base.clone();
    e_usb.handle_input(KodoInput::GoScreen(Screen::Fm), t);
    e_usb.handle_input(KodoInput::SetAudioSource(AudioSource::Usb), t);
    let e_usb = assert_back_equiv(&e_usb, "Fm/Usb", t + 0.3);
    assert_eq!(e_usb.frame().screen, Screen::Home);

    // 2. Maps: panned -> recenter -> Home, plus Confirm overlay over Maps
    let mut e = base.clone();
    e.handle_input(KodoInput::GoScreen(Screen::Maps), t);
    e.handle_input(KodoInput::KeyPress(HardKey::Right), t);
    assert!(e.frame().map.panned);
    let e = assert_back_equiv(&e, "Maps/Panned", t + 0.1);
    assert_eq!(e.frame().screen, Screen::Maps);
    assert!(!e.frame().map.panned);
    let e = assert_back_equiv(&e, "Maps/Centered", t + 0.2);
    assert_eq!(e.frame().screen, Screen::Home);

    let mut e_conf = base.clone();
    e_conf.handle_input(KodoInput::GoScreen(Screen::Maps), t);
    e_conf.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("iPhone"),
            passkey: 123_456,
        },
        t,
    );
    assert!(e_conf.frame().confirm.active.is_some());
    let e_conf = assert_back_equiv(&e_conf, "Maps/ConfirmDialog", t + 0.3);
    assert!(e_conf.frame().confirm.active.is_none());
    assert_eq!(e_conf.frame().screen, Screen::Maps);
}

fn assert_back_equiv_vehicle(base: &KodoEngine, t: f64) {
    for (tab_idx, expected_tab) in [
        (0usize, VehicleTab::IEloop),
        (1, VehicleTab::Maintenance),
        (2, VehicleTab::Economy),
    ] {
        let mut e = base.clone();
        e.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
        if tab_idx > 0 {
            e.handle_input(KodoInput::CommanderRotate(tab_idx as i8), t);
        }
        assert_eq!(e.frame().vehicle.tab, expected_tab);
        let e_tabs = assert_back_equiv(&e, &format!("Vehicle/{expected_tab:?}/Tabs"), t + 0.1);
        assert_eq!(e_tabs.frame().screen, Screen::Home);

        if expected_tab.action_count() > 0 {
            let mut e_act = e.clone();
            if expected_tab == VehicleTab::Economy {
                // Without live telemetry or saved drives, Economy is SereneEmpty and keeps focus in Tabs.
                e_act.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
                assert_eq!(e_act.frame().vehicle.zone, VehicleZone::Tabs);
                e_act.handle_input(
                    KodoInput::EnergyEconomyUpdated(mzd_protocol::EnergyEconomyEvent {
                        valid_mask: mzd_protocol::EEM_VALID_REGEN_EQUIP
                            | mzd_protocol::EEM_VALID_CLUSTER_AVG,
                        regen_type: 2,
                        cluster_avg_fuel_raw: 750,
                        ..mzd_protocol::EnergyEconomyEvent::default()
                    }),
                    t,
                );
            }
            e_act.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            assert_eq!(e_act.frame().vehicle.zone, VehicleZone::Actions);
            // Physical Back lifts Actions -> Tabs first, then Tabs -> Home; touch `<` exits in 1 tap.
            let mut e_phys = e_act.clone();
            e_phys.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.2);
            assert_eq!(e_phys.frame().screen, Screen::Vehicle);
            assert_eq!(e_phys.frame().vehicle.zone, VehicleZone::Tabs);
            e_phys.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.25);
            assert_eq!(e_phys.frame().screen, Screen::Home);

            let (bx, by) = crate::layout::top_back_hit_rect(Screen::Vehicle)
                .unwrap()
                .center();
            tap_at(&mut e_act, bx, by, t + 0.2, t + 0.22);
            assert_eq!(e_act.frame().screen, Screen::Home);
        }
    }

    // Maintenance Detail (Fixed Oil) -> Distance Slider Adjust -> Detail -> Summary -> Home
    let mut e = base.clone();
    e.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
    e.vehicle_telemetry_mut().maint_schedules.oil.enabled = true;
    e.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    e.handle_input(KodoInput::CommanderRotate(1), t);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(
        e.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );
    assert_eq!(e.nav_stack().depth(), 3);
    e.handle_input(KodoInput::CommanderRotate(2), t);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(e.frame().vehicle.maint_adjusting);

    let e = assert_back_equiv(&e, "Vehicle/MaintDetail/SliderAdjust", t + 0.1);
    assert!(!e.frame().vehicle.maint_adjusting);
    assert!(e.frame().vehicle.maint_editing);
    assert_eq!(
        e.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );

    let mut e_conf = e.clone();
    let (edit_rows, edit_rc) = e_conf
        .vehicle_telemetry()
        .maint_schedules
        .edit_rows(MaintenanceServiceId::Oil);
    let reset_er = edit_rows[..edit_rc]
        .iter()
        .position(|&k| k == MaintenanceEditRowKind::ResetAction)
        .unwrap();
    e_conf.activate_maint_edit_row(MaintenanceServiceId::Oil, reset_er);
    assert!(e_conf.frame().confirm.active.is_some());
    let e_conf = assert_back_equiv(&e_conf, "Vehicle/MaintDetail/Confirm", t + 0.15);
    assert!(e_conf.frame().confirm.active.is_none());
    assert_eq!(
        e_conf.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );

    let e = assert_back_equiv(&e, "Vehicle/MaintDetail/Oil", t + 0.2);
    assert!(!e.frame().vehicle.maint_editing);
    assert_eq!(e.nav_route(), NavRoute::Vehicle(VehicleTab::Maintenance));
    assert_eq!(e.nav_stack().depth(), 2);

    let mut e_touch = e.clone();
    let (bx, by) = crate::layout::top_back_hit_rect(Screen::Vehicle)
        .unwrap()
        .center();
    tap_at(&mut e_touch, bx, by, t + 0.3, t + 0.32);
    assert_eq!(e_touch.frame().screen, Screen::Home);

    let mut e = e;
    e.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.3);
    assert_eq!(e.frame().screen, Screen::Vehicle);
    assert_eq!(e.frame().vehicle.zone, VehicleZone::Tabs);
    let e = assert_back_equiv(&e, "Vehicle/MaintTabs", t + 0.35);
    assert_eq!(e.frame().screen, Screen::Home);
    assert_eq!(e.nav_route(), NavRoute::Home);
}

fn assert_back_equiv_settings(base: &KodoEngine, t: f64) {
    for cat_id in [
        SettingCategoryId::Audio,
        SettingCategoryId::Vehicle,
        SettingCategoryId::Display,
        SettingCategoryId::CarPlay,
        SettingCategoryId::System,
    ] {
        let mut e = base.clone();
        e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
        e.handle_input(KodoInput::FocusSettingsCategory(cat_id), t);
        assert_eq!(e.nav_route(), NavRoute::Settings(cat_id));
        let e_rail = assert_back_equiv(&e, &format!("Settings/{cat_id:?}/Rail"), t + 0.1);
        assert_eq!(e_rail.frame().screen, Screen::Home);

        let mut e_pane = e.clone();
        e_pane.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        assert_eq!(e_pane.frame().set_zone, SettingsZone::Pane);
        // Physical Back lifts Pane -> Rail (staying in Settings on the active tab), then Rail -> Home;
        // top-left `<` touch exits directly to Home in 1 tap.
        let mut e_phys = e_pane.clone();
        e_phys.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.2);
        assert_eq!(e_phys.frame().screen, Screen::Settings);
        assert_eq!(e_phys.frame().set_zone, SettingsZone::Rail);
        assert_eq!(e_phys.nav_route(), NavRoute::Settings(cat_id));
        e_phys.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.25);
        assert_eq!(e_phys.frame().screen, Screen::Home);

        let (bx, by) = crate::layout::top_back_hit_rect(Screen::Settings)
            .unwrap()
            .center();
        tap_at(&mut e_pane, bx, by, t + 0.2, t + 0.22);
        assert_eq!(e_pane.frame().screen, Screen::Home);
    }

    // Settings -> Display Slider Adjust -> Pane -> Rail -> Home (touch `<` leaves Pane in 1 tap)
    let mut e = base.clone();
    e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    e.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        t,
    );
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    e.handle_input(KodoInput::CommanderRotate(1), t);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(e.frame().set_zone, SettingsZone::Adjust);
    let mut e = assert_back_equiv(&e, "Settings/Display/SliderAdjust", t + 0.1);
    assert_eq!(e.frame().screen, Screen::Settings);
    assert_eq!(e.frame().set_zone, SettingsZone::Pane);
    e.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.2);
    assert_eq!(e.frame().screen, Screen::Settings);
    assert_eq!(e.frame().set_zone, SettingsZone::Rail);
    let e = assert_back_equiv(&e, "Settings/Display/PostAdjustRail", t + 0.25);
    assert_eq!(e.frame().screen, Screen::Home);

    // Settings -> Phones inline expanded phone -> collapse -> Rail -> Home
    let mut e = base.clone();
    e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    e.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        t,
    );
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    e.handle_input(KodoInput::CommanderRotate(1), t);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(e.frame().expanded_phone_idx, Some(0));
    let mut e = assert_back_equiv(&e, "Settings/Phones/ExpandedPhone", t + 0.1);
    assert_eq!(e.frame().screen, Screen::Settings);
    assert_eq!(e.frame().expanded_phone_idx, None);
    assert_eq!(e.frame().set_zone, SettingsZone::Pane);
    e.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.2);
    assert_eq!(e.frame().screen, Screen::Settings);
    assert_eq!(e.frame().set_zone, SettingsZone::Rail);
    let e = assert_back_equiv(&e, "Settings/Phones/CollapsedRail", t + 0.25);
    assert_eq!(e.frame().screen, Screen::Home);

    assert_back_equiv_settings_groups(base, t);
}

fn assert_back_equiv_settings_groups(base: &KodoEngine, t: f64) {
    // ALL 5 OEM Vehicle SettingsGroups (0..=4) in BOTH Pane AND Adjust!
    for group in VehicleSettingsGroup::ALL {
        let mut e = base.clone();
        e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
        e.handle_input(
            KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
            t,
        );
        e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        if group.index() > 0 {
            e.handle_input(KodoInput::CommanderRotate(group.index() as i8), t);
        }
        e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        assert_eq!(e.nav_route(), NavRoute::SettingsGroup(group.as_u8()));
        assert_eq!(e.frame().set_zone, SettingsZone::Pane);

        let adj_row = e
            .active_settings_rows()
            .iter()
            .position(|r| {
                matches!(
                    r.kind,
                    SettingKind::Slider { .. } | SettingKind::Cycle { .. }
                )
            })
            .expect("every OEM Vehicle group has at least one Slider or Cycle row");
        if adj_row > 0 {
            e.handle_input(KodoInput::CommanderRotate(adj_row as i8), t);
        }
        e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        assert_eq!(e.frame().set_zone, SettingsZone::Adjust);

        let e = assert_back_equiv(
            &e,
            &format!("Settings/SettingsGroup({group:?})/Adjust"),
            t + 0.1,
        );
        assert_eq!(e.nav_route(), NavRoute::SettingsGroup(group.as_u8()));
        assert_eq!(e.frame().set_zone, SettingsZone::Pane);

        let e = assert_back_equiv(
            &e,
            &format!("Settings/SettingsGroup({group:?})/Pop"),
            t + 0.2,
        );
        assert_eq!(
            e.nav_route(),
            NavRoute::Settings(SettingCategoryId::Vehicle)
        );
        assert_eq!(
            e.frame().set_row_idx,
            group.index(),
            "popping {group:?} must preserve focus on that group's row in Vehicle root"
        );

        assert_eq!(e.frame().set_zone, SettingsZone::Pane);
        let mut e_phys = e.clone();
        e_phys.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.3);
        assert_eq!(e_phys.frame().screen, Screen::Settings);
        assert_eq!(e_phys.frame().set_zone, SettingsZone::Rail);
        let e_phys = assert_back_equiv(
            &e_phys,
            &format!("Settings/SettingsGroup({group:?})/ParentRailToHome"),
            t + 0.35,
        );
        assert_eq!(e_phys.frame().screen, Screen::Home);

        let mut e_touch = e;
        let (bx, by) = crate::layout::top_back_hit_rect(Screen::Settings)
            .unwrap()
            .center();
        tap_at(&mut e_touch, bx, by, t + 0.3, t + 0.32);
        assert_eq!(e_touch.frame().screen, Screen::Home);
    }

    let mut e = base.clone();
    e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    e.open_confirm(ConfirmKind::ClearPairings);
    let e = assert_back_equiv(&e, "Settings/ConfirmDialog", t + 0.1);
    assert!(e.frame().confirm.active.is_none());
    assert_eq!(e.frame().screen, Screen::Settings);
}

fn assert_back_equiv_standby_and_warnings(base: &KodoEngine, t: f64) {
    use mzd_protocol::{
        VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
    };

    // 5. CarPlayStandby: DeviceList (idle & connecting), Pairing (from Settings), Fault
    let mut e = base.clone();
    e.carplay_live = false;
    e.bt.standby_mode = StandbyMode::DeviceList;
    e.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t);
    let e_idle = assert_back_equiv(&e, "CarPlayStandby/DeviceListIdle", t + 0.1);
    assert_eq!(e_idle.frame().screen, Screen::Home);

    let mut e_conn = e.clone();
    e_conn.initiate_connect_device(0, true);
    let e_conn = assert_back_equiv(&e_conn, "CarPlayStandby/DeviceListConnecting", t + 0.1);
    assert_eq!(e_conn.frame().screen, Screen::CarPlayStandby);
    let e_conn = assert_back_equiv(&e_conn, "CarPlayStandby/DeviceListPostCancel", t + 0.2);
    assert_eq!(e_conn.frame().screen, Screen::Home);

    let mut e_pair_settings = base.clone();
    e_pair_settings.carplay_live = false;
    e_pair_settings.bt.standby_mode = StandbyMode::Pairing;
    e_pair_settings.bt.pairing.start();
    e_pair_settings.bt.pairing_origin_screen = Screen::Settings;
    e_pair_settings.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t);
    assert_eq!(e_pair_settings.nav_stack().depth(), 3);
    let e_pair_settings = assert_back_equiv(
        &e_pair_settings,
        "CarPlayStandby/PairingFromSettings",
        t + 0.1,
    );
    assert_eq!(e_pair_settings.frame().screen, Screen::Settings);

    let mut e_fault = base.clone();
    e_fault.carplay_live = false;
    e_fault.bt.standby_mode = StandbyMode::Fault;
    e_fault.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t);
    let e_fault = assert_back_equiv(&e_fault, "CarPlayStandby/Fault", t + 0.1);
    assert_eq!(e_fault.frame().screen, Screen::Home);

    // 6a. Populated Warnings Detail -> List -> Maintenance(row 3) -> Home
    let mut e = base.clone();
    e.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        }),
        t,
    );
    assert_eq!(
        e.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    assert_eq!(e.frame().confirm.active, None);

    e.handle_input(KodoInput::GoScreen(Screen::Vehicle), t + 0.04);
    e.select_vehicle_tab(VehicleTab::Maintenance);
    e.open_vehicle_warning_detail(WarningId::OilPressure);
    assert_eq!(
        e.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );
    assert_eq!(e.nav_stack().depth(), 4);

    let e = assert_back_equiv(&e, "Vehicle/WarningDetail", t + 0.1);
    assert_eq!(e.nav_route(), NavRoute::VehicleWarningsList);
    assert_eq!(e.nav_stack().depth(), 3);

    let e = assert_back_equiv(&e, "Vehicle/WarningsListPopulated", t + 0.2);
    assert_eq!(e.nav_route(), NavRoute::Vehicle(VehicleTab::Maintenance));
    assert_eq!(
        e.frame().vehicle.maint_focus_row,
        crate::layout::VEHICLE_MAINT_WARNINGS_ROW
    );
    assert_eq!(e.nav_stack().depth(), 2);

    assert_eq!(e.frame().vehicle.zone, VehicleZone::Actions);
    let mut e_touch = e.clone();
    let (bx, by) = crate::layout::top_back_hit_rect(Screen::Vehicle)
        .unwrap()
        .center();
    tap_at(&mut e_touch, bx, by, t + 0.3, t + 0.32);
    assert_eq!(e_touch.frame().screen, Screen::Home);

    let mut e = e;
    e.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.3);
    assert_eq!(e.frame().screen, Screen::Vehicle);
    assert_eq!(e.frame().vehicle.zone, VehicleZone::Tabs);
    let e = assert_back_equiv(&e, "Vehicle/MaintPostWarningsTabs", t + 0.35);
    assert_eq!(e.frame().screen, Screen::Home);
    assert_eq!(e.nav_route(), NavRoute::Home);

    // 6b. Empty Warnings List -> Maintenance(row 3)
    let mut e_empty = base.clone();
    e_empty.handle_input(KodoInput::GoScreen(Screen::Vehicle), t + 0.04);
    e_empty.select_vehicle_tab(VehicleTab::Maintenance);
    e_empty.open_vehicle_warnings_list();
    assert_eq!(e_empty.nav_route(), NavRoute::VehicleWarningsList);
    let e_empty = assert_back_equiv(&e_empty, "Vehicle/WarningsListEmpty", t + 0.1);
    assert_eq!(
        e_empty.nav_route(),
        NavRoute::Vehicle(VehicleTab::Maintenance)
    );
    assert_eq!(
        e_empty.frame().vehicle.maint_focus_row,
        crate::layout::VEHICLE_MAINT_WARNINGS_ROW
    );

    // 6c. Critical Warning modal open over Vehicle -> Back and top-left '<' both dismiss cleanly
    let mut e_crit = base.clone();
    e_crit.handle_input(KodoInput::GoScreen(Screen::Vehicle), t + 0.04);
    e_crit.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_OIL_PRESSURE,
            ..Default::default()
        }),
        t + 0.06,
    );
    assert_eq!(
        e_crit.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    let e_crit = assert_back_equiv(&e_crit, "Vehicle/CriticalWarningModal", t + 0.1);
    assert_eq!(e_crit.frame().confirm.active, None);
    assert_eq!(e_crit.frame().screen, Screen::Vehicle);
}

#[test]
fn back_key_and_top_back_touch_never_diverge() {
    let (base, t) = make_fully_equipped_engine(false);
    assert_back_equiv_fm_and_maps(&base, t);
    assert_back_equiv_vehicle(&base, t);
    assert_back_equiv_settings(&base, t);
    assert_back_equiv_standby_and_warnings(&base, t);
}

fn assert_nav_stack_unit_invariants() {
    let mut stack = NavStack::new();
    assert_eq!(stack.len(), 1);
    assert_eq!(stack.depth(), 1);
    assert_eq!(stack.top(), NavRoute::Home);
    assert_eq!(stack.parent(), None);
    assert_eq!(stack.pop(), None, "root Home must never pop");
    assert!(stack.push(NavRoute::Vehicle(VehicleTab::Maintenance)));
    assert!(
        !stack.push(NavRoute::Vehicle(VehicleTab::Maintenance)),
        "idempotent top push"
    );
    assert!(stack.push(NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)));
    assert_eq!(stack.depth(), 3);
    assert_eq!(
        stack.parent(),
        Some(NavRoute::Vehicle(VehicleTab::Maintenance))
    );
    assert_eq!(
        stack.pop(),
        Some(NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil))
    );
    assert_eq!(stack.top(), NavRoute::Vehicle(VehicleTab::Maintenance));
    assert_eq!(stack.depth(), 2);
}

#[test]
fn wave32a_nav_stack_lifecycle_maint_detail_single_back_and_reverse_preservation() {
    use crate::layout::{HIT_TOP_BACK, VEHICLE_TAB_XS_3, VEHICLE_TAB_Y, vehicle_maint_row_y};
    use mzd_protocol::{EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent};

    assert_nav_stack_unit_invariants();

    let mut eng = wake_engine();
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP,
            regen_type: 2,
            ..EnergyEconomyEvent::default()
        }),
        1.0,
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.0);
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 1.0);

    tap_at(&mut eng, VEHICLE_TAB_XS_3[1], VEHICLE_TAB_Y, t, t + 0.02);
    assert_eq!(eng.nav_route(), NavRoute::Vehicle(VehicleTab::Maintenance));
    tap_at(&mut eng, 560.0, vehicle_maint_row_y(0), t + 0.05, t + 0.07);
    assert!(eng.frame().vehicle.maint_editing);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );
    assert_eq!(eng.nav_stack().depth(), 3);

    tap_at(&mut eng, 420.0, 142.0, t + 0.10, t + 0.12);
    assert!(eng.frame().vehicle.maint_editing);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );

    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.15);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.20);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert!(eng.frame().vehicle.maint_editing);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );

    tap_at(
        &mut eng,
        VEHICLE_TAB_XS_3[1],
        VEHICLE_TAB_Y,
        t + 0.25,
        t + 0.27,
    );
    assert!(!eng.frame().vehicle.maint_editing);
    assert_eq!(eng.nav_route(), NavRoute::Vehicle(VehicleTab::Maintenance));
    assert_eq!(eng.nav_stack().depth(), 2);

    tap_at(&mut eng, 560.0, vehicle_maint_row_y(1), t + 0.30, t + 0.32);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Tires)
    );
    let (bx, by) = HIT_TOP_BACK.center();
    tap_at(&mut eng, bx, by, t + 0.35, t + 0.37);
    assert!(!eng.frame().vehicle.maint_editing);
    assert_eq!(eng.nav_route(), NavRoute::Vehicle(VehicleTab::Maintenance));
}

fn assert_nav_stack_replace_top_and_pairing_origin() {
    use crate::layout::HIT_TOP_BACK;

    let mut stack = NavStack::new();
    stack.replace_top(NavRoute::Fm);
    assert_eq!(stack.as_slice(), &[NavRoute::Home, NavRoute::Fm]);
    assert_eq!(stack.len(), 2);
    stack.replace_top(NavRoute::Maps);
    assert_eq!(stack.as_slice(), &[NavRoute::Home, NavRoute::Maps]);
    let mut root_only = NavStack::new();
    root_only.replace_top(NavRoute::Home);
    assert_eq!(root_only.as_slice(), &[NavRoute::Home]);
    assert_eq!(root_only.len(), 1);
    assert!(root_only.push(NavRoute::Settings(SettingCategoryId::System)));
    assert!(root_only.push(NavRoute::SettingsWifi));
    assert!(root_only.push(NavRoute::SettingsCarPlayWifi));
    assert!(root_only.push(NavRoute::CarPlayStandby));
    assert_eq!(root_only.len(), NAV_STACK_CAP);
    assert!(root_only.push(NavRoute::Fm));
    assert_eq!(root_only.len(), NAV_STACK_CAP);
    assert_eq!(root_only.as_slice()[0], NavRoute::Home);
    assert_eq!(root_only.top(), NavRoute::Fm);

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::CarPlayConnected(false), 1.0);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 1.0);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        1.0,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.02);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.04);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 1.06);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 1.08);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_zone, SettingsZone::Rail);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 1.09);
    assert_eq!(eng.frame().screen, Screen::Home);
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 1.10);
    eng.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc("Wi-Fi unavailable"))),
        1.12,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.14);
    assert_eq!(eng.frame().screen, Screen::CarPlayStandby);
    assert_eq!(eng.frame().pairing.standby_mode, StandbyMode::Fault);
    assert_eq!(
        eng.nav_stack().as_slice(),
        &[NavRoute::Home, NavRoute::CarPlayStandby]
    );
    let mut eng_touch = eng.clone();
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 1.16);
    let (bx, by) = HIT_TOP_BACK.center();
    tap_at(&mut eng_touch, bx, by, 1.16, 1.18);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng_touch.frame().screen, Screen::Home);
    assert_eq!(eng.nav_stack(), eng_touch.nav_stack());
}

#[test]
fn wave32a_audit_regressions_pairing_origin_reverse_ieloop_replace_top_and_focus_cat() {
    use mzd_protocol::{EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent};

    assert_nav_stack_replace_top_and_pairing_origin();

    // EnergyEconomyUpdated(regen_type=2) during FMVSS 111 Reverse over VehicleMaintDetail(Oil)
    let mut rev_eng = wake_engine();
    assert!(!rev_eng.vehicle_has_ieloop());
    rev_eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 2.0);
    assert_eq!(rev_eng.frame().vehicle.tab, VehicleTab::Maintenance);
    rev_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.04);
    rev_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.06);
    assert!(rev_eng.frame().vehicle.maint_editing);
    assert_eq!(
        rev_eng.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );
    rev_eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 2.08);
    assert_eq!(rev_eng.frame().screen, Screen::Reverse);
    rev_eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP,
            regen_type: 2,
            ..EnergyEconomyEvent::default()
        }),
        2.10,
    );
    rev_eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 2.12);
    assert_eq!(rev_eng.frame().screen, Screen::Vehicle);
    assert_eq!(rev_eng.frame().vehicle.tab, VehicleTab::Maintenance);
    assert!(rev_eng.frame().vehicle.maint_editing);
    assert_eq!(
        rev_eng.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );
    rev_eng.handle_input(KodoInput::KeyPress(HardKey::Back), 2.14);
    assert_eq!(rev_eng.frame().screen, Screen::Vehicle);
    assert!(!rev_eng.frame().vehicle.maint_editing);
    assert_eq!(rev_eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(
        rev_eng.nav_route(),
        NavRoute::Vehicle(VehicleTab::Maintenance)
    );
    rev_eng.handle_input(KodoInput::KeyPress(HardKey::Back), 2.16);
    assert_eq!(rev_eng.frame().screen, Screen::Vehicle);
    assert_eq!(rev_eng.frame().vehicle.zone, VehicleZone::Tabs);
    rev_eng.handle_input(KodoInput::KeyPress(HardKey::Back), 2.18);
    assert_eq!(rev_eng.frame().screen, Screen::Home);

    // FocusSettingsCategory arriving during non-hw Reverse over Screen::Settings keeps NavStack synced!
    let mut cat_eng = wake_engine();
    cat_eng.handle_input(KodoInput::GoScreen(Screen::Settings), 3.0);
    assert_eq!(
        cat_eng.nav_route(),
        NavRoute::Settings(SettingCategoryId::Audio)
    );
    cat_eng.handle_input(KodoInput::GoScreen(Screen::Reverse), 3.02);
    assert_eq!(cat_eng.frame().screen, Screen::Reverse);
    cat_eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        3.04,
    );
    cat_eng.handle_input(KodoInput::KeyPress(HardKey::Back), 3.06);
    assert_eq!(cat_eng.frame().screen, Screen::Settings);
    assert_eq!(
        cat_eng.nav_route(),
        NavRoute::Settings(SettingCategoryId::Display)
    );
    assert_eq!(
        cat_eng.frame().set_cat_idx,
        cat_eng
            .category_index(SettingCategoryId::Display)
            .expect("Display category")
    );
}

fn assert_post_reverse_back_equiv(e: &KodoEngine, full_label: &str, t: f64) {
    use crate::layout::top_back_hit_rect;

    if let Some(back_rect) = top_back_hit_rect(e.frame().screen) {
        let mut a = e.clone();
        let mut b = e.clone();
        let _ = a.drain_actions().count();
        let _ = b.drain_actions().count();
        let (bx, by) = back_rect.center();
        let root_focus_lift = e.frame().confirm.active.is_none()
            && ((matches!(e.nav_route(), NavRoute::Settings(_))
                && e.frame().set_zone == SettingsZone::Pane
                && e.frame().expanded_phone_idx.is_none())
                || (matches!(e.nav_route(), NavRoute::Vehicle(_))
                    && e.frame().vehicle.zone == VehicleZone::Actions));
        a.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.1);
        tap_at(&mut b, bx, by, t + 0.1, t + 0.12);
        if root_focus_lift {
            assert_eq!(a.frame().screen, e.frame().screen);
            assert_eq!(b.frame().screen, Screen::Home);
            a.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.14);
            assert_eq!(
                (a.nav_stack(), a.frame().screen),
                (b.nav_stack(), b.frame().screen),
                "[{full_label}] post-Reverse 2x Back != '<' exit"
            );
            return;
        }
        assert_eq!(
            (
                a.nav_stack(),
                a.frame().screen,
                a.frame().set_zone,
                a.frame().set_row_idx,
                a.frame().confirm.active
            ),
            (
                b.nav_stack(),
                b.frame().screen,
                b.frame().set_zone,
                b.frame().set_row_idx,
                b.frame().confirm.active
            ),
            "[{full_label}] post-Reverse Back != '<' state"
        );
        let acts_a: Vec<_> = a.drain_actions().collect();
        let acts_b: Vec<_> = b.drain_actions().collect();
        assert_eq!(
            acts_a, acts_b,
            "[{full_label}] post-Reverse Back != '<' emitted actions"
        );
    }
}

fn run_reverse_matrix_case(
    base: &KodoEngine,
    t0: f64,
    label: &str,
    setup: &dyn Fn(&mut KodoEngine, f64),
    expect_confirm_preserved: bool,
) {
    for hw_reverse in [true, false] {
        let mode_tag = if hw_reverse { "hw" } else { "sw" };
        let full_label = format!("{label}/{mode_tag}");
        let mut e = base.clone();
        setup(&mut e, t0);
        let t = step_frames(&mut e, 6, 1.0 / 60.0, t0 + 0.05);

        let expected_screen = e.frame().screen;
        let expected_stack = *e.nav_stack();
        let expected_route = e.nav_route();
        let expected_set = (
            e.frame().set_zone,
            e.frame().set_cat_idx,
            e.frame().set_row_idx,
        );
        let expected_veh = (
            e.frame().vehicle.tab,
            e.frame().vehicle.maint_editing,
            e.frame().vehicle.maint_adjusting,
        );
        let expected_confirm = if expect_confirm_preserved {
            e.frame().confirm.active
        } else {
            None
        };

        // Engage Reverse
        let enter_input = if hw_reverse {
            KodoInput::ReverseChanged { engaged: true }
        } else {
            KodoInput::GoScreen(Screen::Reverse)
        };
        e.handle_input(enter_input, t);
        e.handle_input(
            KodoInput::ReverseCameraSignal {
                locked: true,
                warming_up: false,
            },
            t + 0.02,
        );
        let t = step_frames(&mut e, 8, 1.0 / 60.0, t + 0.03);

        // FMVSS 111 Reverse priority invariants
        assert_eq!(
            (
                e.frame().screen,
                e.hw_reverse_engaged(),
                e.frame().confirm.active,
                e.frame().expanded_phone_idx,
                e.frame().night_scrim_alpha,
                e.nav_stack()
            ),
            (
                Screen::Reverse,
                hw_reverse,
                None,
                None,
                0.0,
                &expected_stack
            ),
            "[{full_label}] FMVSS 111 invariants violated during Reverse"
        );

        if hw_reverse {
            e.handle_input(KodoInput::KeyPress(HardKey::Back), t);
            e.handle_input(KodoInput::KeyPress(HardKey::Home), t + 0.01);
            assert_eq!(
                e.frame().screen,
                Screen::Reverse,
                "[{full_label}] hw Reverse must ignore Back/Home"
            );
        }

        // Exit Reverse
        let exit_input = if hw_reverse {
            KodoInput::ReverseChanged { engaged: false }
        } else {
            KodoInput::KeyPress(HardKey::Back)
        };
        e.handle_input(exit_input, t + 0.05);
        let t = step_frames(&mut e, 24, 1.0 / 60.0, t + 0.06);

        assert_eq!(
            (
                e.frame().screen,
                e.nav_stack(),
                e.nav_route(),
                e.frame().confirm.active,
                e.frame().expanded_phone_idx
            ),
            (
                expected_screen,
                &expected_stack,
                expected_route,
                expected_confirm,
                None
            ),
            "[{full_label}] route/stack/confirm not restored after Reverse exit"
        );
        if expected_screen == Screen::Settings {
            assert_eq!(
                (
                    e.frame().set_zone,
                    e.frame().set_cat_idx,
                    e.frame().set_row_idx
                ),
                expected_set,
                "[{full_label}] settings sub-state"
            );
        }
        if expected_screen == Screen::Vehicle {
            assert_eq!(
                (
                    e.frame().vehicle.tab,
                    e.frame().vehicle.maint_editing,
                    e.frame().vehicle.maint_adjusting
                ),
                expected_veh,
                "[{full_label}] vehicle sub-state"
            );
        }

        assert_post_reverse_back_equiv(&e, &full_label, t);
    }
}

fn assert_reverse_matrix_core_and_vehicle(base: &KodoEngine, t0: f64) {
    // 1. Home (Stop 0, Stop 2, Device Horizon)
    run_reverse_matrix_case(
        base,
        t0,
        "Home/Stop0",
        &|e, t| {
            e.disarm_boot_auto_launch();
            e.handle_input(KodoInput::GoScreen(Screen::Home), t);
        },
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Home/Stop2",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Home), t);
            e.handle_input(KodoInput::CommanderRotate(2), t);
        },
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Home/DeviceHorizon",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Home), t);
            e.handle_input(KodoInput::KeyPress(HardKey::Down), t);
            assert!(e.frame().pairing.horizon.is_device_horizon_open());
        },
        false,
    );

    // 2. CarPlay, 3. FM / USB, 4. Maps
    run_reverse_matrix_case(
        base,
        t0,
        "CarPlay",
        &|e, t| e.handle_input(KodoInput::GoScreen(Screen::CarPlay), t),
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Fm/Presets",
        &|e, t| e.handle_input(KodoInput::GoScreen(Screen::Fm), t),
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Fm/FineTune",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Fm), t);
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        },
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Fm/Usb",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Fm), t);
            e.handle_input(KodoInput::SetAudioSource(AudioSource::Usb), t);
        },
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Maps/Centered",
        &|e, t| e.handle_input(KodoInput::GoScreen(Screen::Maps), t),
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Maps/Panned",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Maps), t);
            e.handle_input(KodoInput::KeyPress(HardKey::Right), t);
        },
        false,
    );

    // 5. Vehicle & 6. VehicleMaintDetail
    for (tab_idx, tab_name) in [(0i8, "IEloop"), (1, "Maintenance"), (2, "Economy")] {
        run_reverse_matrix_case(
            base,
            t0,
            &format!("Vehicle/{tab_name}"),
            &move |e, t| {
                e.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
                if tab_idx > 0 {
                    e.handle_input(KodoInput::CommanderRotate(tab_idx), t);
                }
            },
            false,
        );
    }
    run_reverse_matrix_case(
        base,
        t0,
        "VehicleMaintDetail/OilBrowse",
        &|e, t| {
            e.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
            e.vehicle_telemetry_mut().maint_schedules.oil.enabled = true;
            e.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
            e.handle_input(KodoInput::CommanderRotate(1), t);
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        },
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "VehicleMaintDetail/OilSliderAdjust",
        &|e, t| {
            e.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
            e.vehicle_telemetry_mut().maint_schedules.oil.enabled = true;
            e.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
            e.handle_input(KodoInput::CommanderRotate(1), t);
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            e.handle_input(KodoInput::CommanderRotate(2), t);
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            assert!(e.frame().vehicle.maint_adjusting);
        },
        false,
    );
}

fn assert_reverse_matrix_settings_and_standby(base: &KodoEngine, t0: f64) {
    // 7. Settings (Audio, Vehicle, Display, CarPlay + inline expanded phone, System)
    for cat_id in [
        SettingCategoryId::Audio,
        SettingCategoryId::Vehicle,
        SettingCategoryId::Display,
        SettingCategoryId::CarPlay,
        SettingCategoryId::System,
    ] {
        run_reverse_matrix_case(
            base,
            t0,
            &format!("Settings/{cat_id:?}"),
            &move |e, t| {
                e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
                e.handle_input(KodoInput::FocusSettingsCategory(cat_id), t);
                e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            },
            false,
        );
    }
    run_reverse_matrix_case(
        base,
        t0,
        "Settings/PhonesExpandedCollapse",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
            e.handle_input(
                KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
                t,
            );
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            e.handle_input(KodoInput::CommanderRotate(1), t);
            e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
            assert_eq!(e.frame().expanded_phone_idx, Some(0));
        },
        false,
    );

    // 8. ALL 5 SettingsGroup(0..=4) in BOTH Pane AND mid-Adjust!
    for group in VehicleSettingsGroup::ALL {
        run_reverse_matrix_case(
            base,
            t0,
            &format!("SettingsGroup/{group:?}/Pane"),
            &move |e, t| {
                e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
                e.open_vehicle_settings_group(group);
            },
            false,
        );
        run_reverse_matrix_case(
            base,
            t0,
            &format!("SettingsGroup/{group:?}/Adjust"),
            &move |e, t| {
                e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
                e.open_vehicle_settings_group(group);
                let adj_row = e
                    .active_settings_rows()
                    .iter()
                    .position(|r| {
                        matches!(
                            r.kind,
                            SettingKind::Slider { .. } | SettingKind::Cycle { .. }
                        )
                    })
                    .unwrap();
                if adj_row > 0 {
                    e.handle_input(KodoInput::CommanderRotate(adj_row as i8), t);
                }
                e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
                assert_eq!(e.frame().set_zone, SettingsZone::Adjust);
            },
            false,
        );
    }

    // 9. CarPlayStandby (Pairing from Home & Settings, Fault, DeviceList)
    for (tag, mode, origin) in [
        ("PairingFromHome", StandbyMode::Pairing, Some(Screen::Home)),
        (
            "PairingFromSettings",
            StandbyMode::Pairing,
            Some(Screen::Settings),
        ),
        ("Fault", StandbyMode::Fault, None),
        ("DeviceList", StandbyMode::DeviceList, None),
    ] {
        run_reverse_matrix_case(
            base,
            t0,
            &format!("CarPlayStandby/{tag}"),
            &move |e, t| {
                e.carplay_live = false;
                e.bt.standby_mode = mode;
                if let Some(orig) = origin {
                    e.bt.pairing.start();
                    e.bt.pairing_origin_screen = orig;
                }
                e.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t);
            },
            false,
        );
    }
}

fn assert_reverse_matrix_overlays_and_vol_hud(base: &KodoEngine, t0: f64) {
    use crate::layout::HIT_TOP_BACK;

    // 10. Active Confirm modals (non-SSP cleared at 0 ms; SSP hidden during Reverse & restored on exit)
    run_reverse_matrix_case(
        base,
        t0,
        "Overlay/ConfirmClearPairings",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
            e.open_confirm(ConfirmKind::ClearPairings);
            assert!(e.frame().confirm.active.is_some());
        },
        false,
    );
    run_reverse_matrix_case(
        base,
        t0,
        "Overlay/ConfirmSspPasskey",
        &|e, t| {
            e.handle_input(KodoInput::GoScreen(Screen::Settings), t);
            e.handle_input(
                KodoInput::SspConfirmRequest {
                    device_name: StackStr::from_str_trunc("Alex's iPhone"),
                    passkey: 482_910,
                },
                t,
            );
            assert!(matches!(
                e.frame().confirm.active,
                Some(ConfirmKind::SspPasskey { .. })
            ));
        },
        true,
    );

    // 11. Active VolumeHud (Music & Nav latched)
    for (stream, tag) in [(AudioStream::Music, "Music"), (AudioStream::Nav, "Nav")] {
        for hw_reverse in [true, false] {
            let mut e = base.clone();
            e.handle_input(KodoInput::GoScreen(Screen::Settings), t0);
            e.open_vehicle_settings_group(VehicleSettingsGroup::Lighting);
            e.handle_input(
                KodoInput::VolumeUiSync {
                    display_stream: stream,
                    latched_stream: stream,
                    level: 22,
                    music_muted: false,
                    show_overlay: true,
                    is_user_mute: false,
                },
                t0 + 0.02,
            );
            let t = step_frames(&mut e, 20, 1.0 / 60.0, t0 + 0.04);
            assert_eq!(
                e.frame().volume.phase,
                VolHudPhase::Shown,
                "VolumeHud/{tag} should be shown before Reverse"
            );

            let enter = if hw_reverse {
                KodoInput::ReverseChanged { engaged: true }
            } else {
                KodoInput::GoScreen(Screen::Reverse)
            };
            e.handle_input(enter, t);
            e.handle_input(
                KodoInput::ReverseCameraSignal {
                    locked: true,
                    warming_up: false,
                },
                t + 0.02,
            );
            let t = step_frames(&mut e, 10, 1.0 / 60.0, t + 0.03);
            assert_eq!(e.frame().screen, Screen::Reverse);

            let exit = if hw_reverse {
                KodoInput::ReverseChanged { engaged: false }
            } else {
                KodoInput::KeyPress(HardKey::Back)
            };
            e.handle_input(exit, t + 0.02);
            let t = step_frames(&mut e, 160, 1.0 / 60.0, t + 0.04);
            assert_eq!(
                e.frame().volume.phase,
                VolHudPhase::Hidden,
                "VolumeHud/{tag} must cleanly dismiss to Hidden"
            );
            assert_eq!(e.frame().screen, Screen::Settings);
            assert_eq!(
                e.nav_route(),
                NavRoute::SettingsGroup(VehicleSettingsGroup::Lighting.as_u8())
            );

            let mut a = e.clone();
            let mut b = e.clone();
            let (bx, by) = HIT_TOP_BACK.center();
            a.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.1);
            tap_at(&mut b, bx, by, t + 0.1, t + 0.12);
            assert_eq!(a.nav_stack(), b.nav_stack());
            assert_eq!(
                a.nav_route(),
                NavRoute::Settings(SettingCategoryId::Vehicle)
            );
        }
    }
}

#[test]
fn wave32b_exhaustive_reverse_interrupt_state_machine_matrix() {
    let (base, t0) = make_fully_equipped_engine(true);
    assert_reverse_matrix_core_and_vehicle(&base, t0);
    assert_reverse_matrix_settings_and_standby(&base, t0);
    assert_reverse_matrix_overlays_and_vol_hud(&base, t0);
}
