//! Offline Vector Maps (21..26), Capability-Gated OEM Settings (27..33), and Cold Boot (34..37) scenes.

use greenlight_kodo::state::{
    AUDIO_EQ_UI_ORDER, AudioEqDescriptor, AudioEqParam, CapabilitySupport, HOME_STOP_MAPS,
    HalHello, HardKey, HudManeuver, KodoEngine, KodoInput, KodoVehicleState, MapGuidanceUiState,
    MapOrientation, PairedDeviceUi, Screen, SettingCategoryId, StackStr, VEHICLE_BCM_UI_ORDER,
    VehicleSettingDescriptor, VehicleSettingKey, VehicleSettingValue, audio_eq_bounds,
    vehicle_setting_default_i32,
};
use greenlight_maps::{
    ViewportFrame, build_madison_isthmus_store, cull_into_viewport, madison_isthmus_sample_route,
};
use mzd_protocol::{GuestStorageBacking, GuestStorageInfo, VehicleRegion};

use super::host::{PreviewHarness, step_settled};

fn cull_and_shot_map(
    h: &mut PreviewHarness,
    name: &str,
    eng: &KodoEngine,
    store: &mut greenlight_maps::TileStore,
    route: Option<&[greenlight_kodo::state::GeoCoord]>,
    vf: &mut ViewportFrame,
) -> Result<(), String> {
    if let Some((cam, _)) = eng.map_viewport_camera() {
        cull_into_viewport(store, &cam, route, vf).map_err(|e| e.to_string())?;
    }
    h.shot_map(name, eng, Some(vf))
}

pub fn run_maps_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut map_store = build_madison_isthmus_store(1).map_err(|e| e.to_string())?;
    let _ = map_store.preload_zoom(15);
    let _ = map_store.preload_zoom(14);
    let sample_route = madison_isthmus_sample_route();
    let mut map_vf = ViewportFrame::with_default_capacities();
    let pack_center = map_store.pack_center().expect("Madison pack center");

    // 24. Honest Empty State (No .glmap pack installed)
    let mut maps_eng = KodoEngine::new_live();
    let mut mt = 0.0f64;
    maps_eng.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 14,
            date_label: StackStr::from_str_trunc("SUN · DEC 6"),
            clock_valid: true,
            outside_temp_f: Some(42),
        },
        mt,
    );
    step_settled(&mut maps_eng, 90, &mut mt);
    maps_eng.handle_input(KodoInput::KeyPress(HardKey::Nav), mt);
    step_settled(&mut maps_eng, 55, &mut mt);
    h.shot_map("24-maps-no-pack-empty", &maps_eng, None)?;

    // 25. Pack Installed, No GPS Fix Yet (Overview z=12 on pack bounds center)
    maps_eng.handle_input(
        KodoInput::MapPackChanged {
            loaded: true,
            region: StackStr::from_str_trunc(map_store.region_name()),
            center_lat: pack_center.lat_deg,
            center_lon: pack_center.lon_deg,
        },
        mt,
    );
    step_settled(&mut maps_eng, 45, &mut mt);
    cull_and_shot_map(
        h,
        "25-maps-no-gps-overview",
        &maps_eng,
        &mut map_store,
        None,
        &mut map_vf,
    )?;

    // 21. Night Mode Active Vector Map + Brushed Cobalt Route + Zero-Box TBT Banner
    maps_eng.handle_input(
        KodoInput::MapGpsFix {
            lat_deg: 43.0716,
            lon_deg: -89.3792,
            heading_deg: 36.0,
            speed_mps: 13.4,
        },
        mt,
    );
    maps_eng.handle_input(
        KodoInput::MapGuidanceUpdated {
            state: MapGuidanceUiState::Navigating,
            maneuver: HudManeuver::Left,
            distance_to_maneuver_m: 150,
            remaining_distance_m: 1_920,
            eta_seconds: 210,
            road_name: StackStr::from_str_trunc("E Washington Ave"),
            destination_name: StackStr::from_str_trunc("Wisconsin State Capitol"),
        },
        mt,
    );
    maps_eng.handle_input(KodoInput::MapSetZoom(14.6), mt);
    step_settled(&mut maps_eng, 65, &mut mt);
    cull_and_shot_map(
        h,
        "21-maps-night-tbt",
        &maps_eng,
        &mut map_store,
        Some(&sample_route.polyline),
        &mut map_vf,
    )?;

    run_maps_tbt_variants(
        h,
        &mut maps_eng,
        &mut map_store,
        &sample_route.polyline,
        &mut map_vf,
        &mut mt,
    )
}

fn run_maps_tbt_variants(
    h: &mut PreviewHarness,
    maps_eng: &mut KodoEngine,
    map_store: &mut greenlight_maps::TileStore,
    route: &[greenlight_kodo::state::GeoCoord],
    map_vf: &mut ViewportFrame,
    mt: &mut f64,
) -> Result<(), String> {
    // 21b. Zoomed-in z=16 NorthUp at z=15 tile-corner seam
    maps_eng.handle_input(KodoInput::MapSetOrientation(MapOrientation::NorthUp), *mt);
    maps_eng.handle_input(KodoInput::MapSetZoom(16.0), *mt);
    maps_eng.handle_input(
        KodoInput::MapGpsFix {
            lat_deg: 43.0766,
            lon_deg: -89.3735,
            heading_deg: 180.0,
            speed_mps: 0.0,
        },
        *mt,
    );
    maps_eng.handle_input(
        KodoInput::MapGuidanceUpdated {
            state: MapGuidanceUiState::OffRoute,
            maneuver: HudManeuver::OffRoute,
            distance_to_maneuver_m: 0,
            remaining_distance_m: 1_900,
            eta_seconds: 240,
            road_name: StackStr::new(),
            destination_name: StackStr::from_str_trunc("Wisconsin State Capitol"),
        },
        *mt,
    );
    step_settled(maps_eng, 65, mt);
    cull_and_shot_map(
        h,
        "21b-maps-northup-z16-offroute",
        maps_eng,
        map_store,
        Some(route),
        map_vf,
    )?;

    // Restore z=14.6 HeadingUp Navigating for shots 22, 23, 26
    maps_eng.handle_input(KodoInput::MapSetOrientation(MapOrientation::HeadingUp), *mt);
    maps_eng.handle_input(KodoInput::MapSetZoom(14.6), *mt);
    maps_eng.handle_input(
        KodoInput::MapGpsFix {
            lat_deg: 43.0718,
            lon_deg: -89.3792,
            heading_deg: 34.0,
            speed_mps: 11.2,
        },
        *mt,
    );
    maps_eng.handle_input(
        KodoInput::MapGuidanceUpdated {
            state: MapGuidanceUiState::Navigating,
            maneuver: HudManeuver::Left,
            distance_to_maneuver_m: 150,
            remaining_distance_m: 1_900,
            eta_seconds: 240,
            road_name: StackStr::from_str_trunc("E Washington Ave"),
            destination_name: StackStr::from_str_trunc("Wisconsin State Capitol"),
        },
        *mt,
    );
    step_settled(maps_eng, 65, mt);

    // 22. Day Mode Active Vector Map
    maps_eng.handle_input(KodoInput::IlluminationChanged { day_mode: true }, *mt);
    step_settled(maps_eng, 65, mt);
    cull_and_shot_map(
        h,
        "22-maps-day-tbt",
        maps_eng,
        map_store,
        Some(route),
        map_vf,
    )?;
    maps_eng.handle_input(KodoInput::IlluminationChanged { day_mode: false }, *mt);
    step_settled(maps_eng, 65, mt);

    // 23. Off-Center Panned Night Map (center crosshair reticle + bottom-center "Recenter")
    maps_eng.handle_input(KodoInput::KeyPress(HardKey::Right), *mt);
    maps_eng.handle_input(KodoInput::KeyPress(HardKey::Up), *mt + 0.02);
    step_settled(maps_eng, 45, mt);
    cull_and_shot_map(
        h,
        "23-maps-panned-recenter",
        maps_eng,
        map_store,
        Some(route),
        map_vf,
    )?;

    // 26. Home Horizon Stop 2 (Compass/Chevron focal glyph + 4-bead mercury)
    maps_eng.handle_input(KodoInput::MapRecenter, *mt);
    maps_eng.handle_input(KodoInput::KeyPress(HardKey::Home), *mt + 0.02);
    assert_eq!(maps_eng.frame().home_idx, HOME_STOP_MAPS);
    step_settled(maps_eng, 65, mt);
    h.shot("26-home-maps-stop", maps_eng)
}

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
    VehicleSettingDescriptor {
        key_id: key,
        key: key.as_str().to_string(),
        support,
        value_kind: u8::from(!key.is_bool()),
        live_tx,
    }
}

fn bcm_default(key: VehicleSettingKey) -> VehicleSettingValue {
    if key.is_bool() {
        VehicleSettingValue::Bool(vehicle_setting_default_i32(key) != 0)
    } else {
        VehicleSettingValue::Int(vehicle_setting_default_i32(key))
    }
}

fn make_oem_eng(veh_state: KodoVehicleState, now_t: &mut f64) -> KodoEngine {
    let mut e = KodoEngine::new_live();
    e.handle_input(KodoInput::CarPlayConnected(true), *now_t);
    e.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 14,
            date_label: StackStr::from_str_trunc("SUN · DEC 6"),
            clock_valid: true,
            outside_temp_f: Some(42),
        },
        *now_t,
    );
    e.set_system_telemetry(
        "GL_DATA · Persistent",
        "v1.0.0 · i.MX6Q",
        "VIP SPI · Online",
        "Connected · 60 FPS",
    );
    e.handle_input(KodoInput::VehicleCapabilitiesUpdated(veh_state), *now_t);
    e.handle_input(KodoInput::GoScreen(Screen::Settings), *now_t);
    step_settled(&mut e, 55, now_t);
    e
}

pub fn run_oem_settings_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    // 27. Default Fail-Closed Boot (0 verified OEM controls -> 100% honest 4-tab Audio!)
    let mut ot = 60.0f64;
    let oem_default = make_oem_eng(KodoVehicleState::default(), &mut ot);
    h.shot("27-settings-default-4tab-honest", &oem_default)?;

    // 28. Bose External Amp + Verified VBS_AM EQ
    let hello_bose = HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: false,
        hud_support: CapabilitySupport::Unsupported,
        hud_live_tx_enabled: false,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: 0x7f,
        verified_bcm_mask: 0,
        audio_eq: AUDIO_EQ_UI_ORDER
            .iter()
            .map(|&p| eq_desc(p, CapabilitySupport::Verified, true))
            .collect(),
        vehicle_settings: Vec::new(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };
    let st_bose = KodoVehicleState::from_hal_hello(
        &hello_bose,
        60,
        |p| match p {
            AudioEqParam::Bass => 3,
            AudioEqParam::Treble | AudioEqParam::Centerpoint => 1,
            AudioEqParam::Fade => 2,
            AudioEqParam::Balance | AudioEqParam::Audiopilot => 0,
            AudioEqParam::SpeedVolume => 4,
        },
        bcm_default,
    );
    let mut oem_bose = make_oem_eng(st_bose, &mut ot);
    oem_bose.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), ot); // Enter Audio Pane
    step_settled(&mut oem_bose, 40, &mut ot);
    h.shot("28-settings-bose-eq-verified", &oem_bose)?;

    // 29. Bipolar Inline 3-Strand Living Silk Slider on Bass +3
    oem_bose.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), ot); // Expand Bass slider
    step_settled(&mut oem_bose, 45, &mut ot);
    h.shot("29-settings-bose-eq-inline-silk", &oem_bose)?;

    // 30. Scrolled Bose Audio tab
    oem_bose.handle_input(KodoInput::KeyPress(HardKey::Back), ot); // Exit Adjust -> Pane
    for _ in 0..5 {
        oem_bose.handle_input(KodoInput::CommanderRotate(1), ot);
    }
    step_settled(&mut oem_bose, 45, &mut ot);
    h.shot("30-settings-bose-eq-scrolled-toggles", &oem_bose)?;

    // 33. System tab with Bose VBS_AM verified -> read-only "Amplifier: Bose External"
    oem_bose.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        ot,
    );
    oem_bose.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), ot);
    for _ in 0..3 {
        oem_bose.handle_input(KodoInput::CommanderRotate(1), ot);
    }
    step_settled(&mut oem_bose, 45, &mut ot);
    h.shot("33-settings-system-bose-amplifier", &oem_bose)?;

    // 31. Full Verified 5-Tab Layout (Audio · Vehicle · Display · CarPlay · System)
    let hello_full = HalHello {
        has_hud: true,
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: true,
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .filter(|&&k| k != VehicleSettingKey::HudBrightness)
            .map(|&k| bcm_desc(k, CapabilitySupport::Verified, true))
            .collect(),
        ..hello_bose
    };
    let st_full = KodoVehicleState::from_hal_hello(
        &hello_full,
        75,
        |p| match p {
            AudioEqParam::Bass => 3,
            AudioEqParam::Treble | AudioEqParam::Centerpoint => 1,
            AudioEqParam::Fade => 2,
            AudioEqParam::SpeedVolume => 4,
            AudioEqParam::Balance | AudioEqParam::Audiopilot => 0,
        },
        |k| match k {
            VehicleSettingKey::HudHeight => VehicleSettingValue::Int(4),
            VehicleSettingKey::HudTilt => VehicleSettingValue::Int(0),
            VehicleSettingKey::WalkAwayLock
            | VehicleSettingKey::ThreeBlinkTurnSignal
            | VehicleSettingKey::RainSensingWipers => VehicleSettingValue::Bool(true),
            VehicleSettingKey::AutoHeadlightSensitivity => VehicleSettingValue::Int(3),
            VehicleSettingKey::DoorLockMode => VehicleSettingValue::Int(2),
            VehicleSettingKey::AutoRelockTimeSec => VehicleSettingValue::Int(60),
            VehicleSettingKey::InteriorLightTimeoutSec => VehicleSettingValue::Int(15),
            _ => bcm_default(k),
        },
    );
    let mut oem_full = make_oem_eng(st_full, &mut ot);
    oem_full.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        ot,
    );
    oem_full.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), ot); // Enter Vehicle Pane
    step_settled(&mut oem_full, 45, &mut ot);
    h.shot("31-settings-5tab-vehicle-hud-bcm", &oem_full)?;

    // 32. Scrolled 5-Tab Vehicle BCM cycles
    for _ in 0..6 {
        oem_full.handle_input(KodoInput::CommanderRotate(1), ot);
    }
    step_settled(&mut oem_full, 45, &mut ot);
    h.shot("32-settings-5tab-vehicle-bcm-cycles", &oem_full)?;
    Ok(())
}

pub fn run_cold_boot_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut cb_eng = KodoEngine::new_live();
    cb_eng.set_paired_devices(&[PairedDeviceUi::new("iPhone 17", false, true)]);
    cb_eng.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 14,
            date_label: StackStr::from_str_trunc("SUN · DEC 6"),
            clock_valid: true,
            outside_temp_f: Some(58),
        },
        0.0,
    );
    cb_eng.arm_cold_boot_reveal();
    let mut ct = 0.0f64;
    step_settled(&mut cb_eng, 1, &mut ct);

    // 34. Frame-0 pure #000000 zero-shader obsidian scanout (0 draw calls!)
    h.shot("34-cold-boot-frame0-black", &cb_eng)?;
    assert_eq!(
        h.renderer.last_stats().draw_calls,
        0,
        "Frame 0 must issue 0 GL draws"
    );

    // 35. Cold-boot First Breath mid-reveal (~130 ms into ~300 ms bloom)
    cb_eng.begin_cold_boot_reveal();
    step_settled(&mut cb_eng, 8, &mut ct);
    h.shot("35-cold-boot-wake-spark-mid-reveal", &cb_eng)?;

    // 36. Stage 1 Pre-IDR CarPlay Connecting on Home Stop 0
    step_settled(&mut cb_eng, 45, &mut ct);
    h.shot("36-home-carplay-connecting-pre-idr", &cb_eng)?;

    // 37. Stage 2 First-IDR CarPlay Rack-Focus
    h.renderer.seed_demo_textures(false);
    cb_eng.handle_input(KodoInput::CarPlayConnected(true), ct);
    step_settled(&mut cb_eng, 6, &mut ct);
    h.shot("37-carplay-first-idr-rack-focus", &cb_eng)?;
    Ok(())
}
