// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for offline map runtime culling, CarPlay TBT mutual exclusion, and pack discovery.

use super::*;
use greenlight_kodo::state::{MapOrientation, Screen};
use greenlight_maps::{
    MADISON_CAPITOL_COORD, TileStoreConfig, build_madison_isthmus_pack, encode_pack,
};

#[test]
fn maps_runtime_starts_honest_empty_and_culls_zero_alloc_when_pack_installed() {
    let mut eng = KodoEngine::new_live();
    let mut rt = MapRuntime::new_headless();

    // Honest empty boot: no pack, no viewport frame, zero fake cities
    eng.handle_input(KodoInput::GoScreen(Screen::Maps), 1.0);
    for i in 0..45 {
        eng.step(1.0 / 60.0, 1.0 + (i as f64) / 60.0);
    }
    assert!(!rt.has_pack_loaded());
    assert!(!eng.frame().map.pack_loaded);
    assert!(rt.prepare_viewport_frame(&eng).is_none());

    // Install a real TileStore -> honest No-GPS overview centering + zero-alloc culling
    let store = build_madison_isthmus_store(1).unwrap();
    rt.install_store(store, &mut eng, 2.0);
    assert!(rt.has_pack_loaded());
    assert!(eng.frame().map.pack_loaded);
    assert!(!eng.frame().map.gps_valid);
    let caps_before = rt.viewport_frame.capacities();
    let vf = rt.prepare_viewport_frame(&eng).expect("culled frame");
    assert!(vf.stats.features_emitted > 0);
    assert_eq!(rt.viewport_frame.capacities(), caps_before);
}

#[test]
fn maps_runtime_enforces_carplay_tbt_mutual_exclusion_and_discovers_pack_securely() {
    let mut eng = KodoEngine::new_live();
    let mut rt = MapRuntime::new_headless();

    // Yielding to CarPlay blocks native start_route cleanly (zero ClearHud!)
    rt.sync_carplay_tbt_owner(true, &mut eng, 1.0);
    assert_eq!(
        eng.frame().map.guidance_state,
        MapGuidanceUiState::YieldedToCarPlay
    );
    let route = madison_isthmus_sample_route();
    assert_eq!(
        rt.start_route(route.clone(), &mut eng, 1.1),
        Err(MapError::TurnByTurnOwnedByCarPlay)
    );

    // Reclaim for native -> route starts cleanly and emits HUD guidance
    rt.sync_carplay_tbt_owner(false, &mut eng, 1.2);
    let upd = rt.start_route(route, &mut eng, 1.3).expect("route starts");
    assert_eq!(upd.state, GuidanceState::Navigating);
    assert!(upd.hud_command.is_some());
    assert_eq!(
        eng.frame().map.guidance_state,
        MapGuidanceUiState::Navigating
    );

    // Verify secure .glmap pack discovery from an allowed temp root
    let dir = std::env::temp_dir().join(format!("greenlight_maps_discover_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bytes = encode_pack(&build_madison_isthmus_pack(1)).unwrap();
    let pack_path = dir.join("region.glmap");
    std::fs::write(&pack_path, &bytes).unwrap();

    let cfg = TileStoreConfig::for_test_root(&dir);
    let (found_path, found_store) = discover_best_glmap_pack(&cfg).expect("pack discovered");
    assert_eq!(found_path, pack_path);
    assert_eq!(found_store.region_name(), "Madison WI Isthmus");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn p1_1_cull_cache_key_includes_anchor_y_frac_and_p2_3_epoch_drops_stale_loader_payload() {
    let mut eng = KodoEngine::new_live();
    let mut rt = MapRuntime::new_headless();
    eng.handle_input(KodoInput::GoScreen(Screen::Maps), 1.0);
    for i in 0..45 {
        eng.step(1.0 / 60.0, 1.0 + (i as f64) / 60.0);
    }

    // HeadingUp -> NorthUp at heading=0.0 shifts vehicle_anchor_y_frac 0.68 -> 0.50 (86.4 px)
    // and MUST invalidate last_cull_key instead of returning a stale ViewportFrame!
    let store = build_madison_isthmus_store(1).unwrap();
    rt.install_store(store, &mut eng, 2.0);
    eng.handle_input(
        KodoInput::MapGpsFix {
            lat_deg: MADISON_CAPITOL_COORD.lat_deg,
            lon_deg: MADISON_CAPITOL_COORD.lon_deg,
            heading_deg: 0.0,
            speed_mps: 10.0,
        },
        2.1,
    );
    for i in 0..45 {
        eng.step(1.0 / 60.0, 2.1 + (i as f64) / 60.0);
    }
    assert_eq!(eng.frame().map.orientation, MapOrientation::HeadingUp);
    let y_heading_up = {
        let vf = rt.prepare_viewport_frame(&eng).expect("heading-up frame");
        vf.vertices[0].y
    };

    eng.handle_input(KodoInput::MapSetOrientation(MapOrientation::NorthUp), 3.0);
    eng.step(1.0 / 60.0, 3.02);
    let y_north_up = {
        let vf = rt.prepare_viewport_frame(&eng).expect("north-up frame");
        vf.vertices[0].y
    };
    let dy = (y_heading_up - y_north_up).abs();
    assert!(
        (dy - 86.4).abs() < 1.5,
        "HeadingUp (0.68) -> NorthUp (0.50) at heading=0 must re-cull and shift projected Y by ~86.4 px (got dy={dy:.2})"
    );

    // Stale in-flight payload queued BEFORE clear_pack_and_route must be dropped by epoch guard!
    let (ev_tx, ev_rx) = mpsc::sync_channel::<LoadedPackPayload>(4);
    rt.ev_rx = Some(ev_rx);
    let stale_epoch = rt.loader_epoch.load(Ordering::Acquire);
    let _ = rt.clear_pack_and_route(&mut eng, 3.5);
    assert!(!rt.has_pack_loaded());
    assert!(!eng.frame().map.pack_loaded);

    // Simulate late worker delivering a payload stamped with the pre-clear epoch
    let late_store = build_madison_isthmus_store(1).unwrap();
    ev_tx
        .try_send(LoadedPackPayload {
            epoch: stale_epoch,
            store: Some(late_store),
            region: "Madison WI Isthmus".into(),
            center: Some(MADISON_CAPITOL_COORD),
        })
        .unwrap();
    rt.poll_loader(&mut eng, 3.6);
    assert!(
        !rt.has_pack_loaded() && !eng.frame().map.pack_loaded,
        "stale pre-clear loader payload must be dropped by epoch guard"
    );
}
