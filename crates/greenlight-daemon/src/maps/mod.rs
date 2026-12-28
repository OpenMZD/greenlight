// SPDX-License-Identifier: GPL-3.0-or-later
//! Non-Blocking Offline Vector Map Pack Loader, 60 FPS Viewport Culler & Turn-by-Turn Bridge (`#24`).
//!
//! Safety & Real-Silicon CMU Invariants:
//! - **Zero disk I/O on the 60 Hz compositor thread**: `.glmap` scanning, root-anchored `openat`
//!   verification (`read_pack_file_secure`), dual-CRC32 checks, and `preload_zoom` run strictly on
//!   the background `gl-maps-loader` worker thread.
//! - **100% Honest Production Behavior**: NEVER auto-loads hardcoded Madison, WI fixture data on
//!   boot! When no `.glmap` pack exists under allowed directories (`/mnt/data/greenlight-data/maps`,
//!   `/data/maps`, `/var/lib/greenlight/maps`, `/mnt/usb/maps`, `/run/mzd/maps`), `KodoEngine`
//!   remains in its honest `"No Offline Map Installed"` empty state.
//! - **Zero-Alloc 60 FPS Culling**: reuses one pre-allocated [`ViewportFrame`] and skips redundant
//!   re-culling when camera/route/pack state is unchanged.
//! - **CarPlay `#2` & FMVSS 111 Safety**: enforces strict `turnByTurn` mutual exclusion with CarPlay
//!   (never erasing CarPlay's active HUD arrow) and suppresses display wake triggers while hardware
//!   Reverse is engaged.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod loader;

pub use loader::build_map_store_config;
#[cfg(test)]
pub use loader::discover_best_glmap_pack;

use greenlight_kodo::state::{KodoEngine, KodoInput, MapGuidanceUiState, StackStr};
use greenlight_maps::{
    GeoCoord, GpsFix, GuidanceConfig, GuidanceEngine, GuidanceState, GuidanceUpdate, HudCommand,
    HudManeuver, MapError, RoutePlan, TileStore, ViewportFrame, build_madison_isthmus_store,
    cull_into_viewport, madison_isthmus_sample_route,
};
use loader::{LoadedPackPayload, MapLoaderCmd, run_loader_worker};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;

fn map_guidance_state_to_ui(st: GuidanceState) -> MapGuidanceUiState {
    match st {
        GuidanceState::Idle => MapGuidanceUiState::Idle,
        GuidanceState::Navigating => MapGuidanceUiState::Navigating,
        GuidanceState::OffRoute => MapGuidanceUiState::OffRoute,
        GuidanceState::Arrived => MapGuidanceUiState::Arrived,
        GuidanceState::YieldedToCarPlay => MapGuidanceUiState::YieldedToCarPlay,
    }
}

/// Non-blocking 60 Hz Offline Vector Maps runtime owned by the daemon supervisor loop (`#24`).
pub struct MapRuntime {
    cmd_tx: Option<SyncSender<MapLoaderCmd>>,
    ev_rx: Option<Receiver<LoadedPackPayload>>,
    loader_epoch: Arc<AtomicU64>,
    store: Option<TileStore>,
    viewport_frame: ViewportFrame,
    guidance: GuidanceEngine,
    active_route: Option<RoutePlan>,
    carplay_owns_tbt: bool,
    pack_gen: u64,
    route_gen: u64,
    last_cull_key: Option<(i32, i32, u8, i32, u16, u64, u64)>,
    has_valid_frame: bool,
}

impl MapRuntime {
    /// Create a headless/unit-test `MapRuntime` without spawning background threads.
    #[cfg(test)]
    pub fn new_headless() -> Self {
        Self {
            cmd_tx: None,
            ev_rx: None,
            loader_epoch: Arc::new(AtomicU64::new(0)),
            store: None,
            viewport_frame: ViewportFrame::with_default_capacities(),
            guidance: GuidanceEngine::new(GuidanceConfig::default()),
            active_route: None,
            carplay_owns_tbt: false,
            pack_gen: 0,
            route_gen: 0,
            last_cull_key: None,
            has_valid_frame: false,
        }
    }

    /// Spawn the non-blocking background `gl-maps-loader` thread that scans allowed directories
    /// for `.glmap` packs and pre-warms tiles completely off the 60 Hz render loop.
    pub fn spawn_native() -> Self {
        let cfg = build_map_store_config();
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<MapLoaderCmd>(8);
        let (ev_tx, ev_rx) = mpsc::sync_channel::<LoadedPackPayload>(4);
        let loader_epoch = Arc::new(AtomicU64::new(0));
        let worker_epoch = Arc::clone(&loader_epoch);

        if let Err(e) = thread::Builder::new()
            .name("gl-maps-loader".to_string())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                unsafe {
                    let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 5);
                }
                run_loader_worker(cfg, worker_epoch, cmd_rx, ev_tx);
            })
        {
            gl_warn!("GREENLIGHT_MAPS_LOADER_SPAWN_ERR: {e}");
        }

        Self {
            cmd_tx: Some(cmd_tx),
            ev_rx: Some(ev_rx),
            loader_epoch,
            store: None,
            viewport_frame: ViewportFrame::with_default_capacities(),
            guidance: GuidanceEngine::new(GuidanceConfig::default()),
            active_route: None,
            carplay_owns_tbt: false,
            pack_gen: 0,
            route_gen: 0,
            last_cull_key: None,
            has_valid_frame: false,
        }
    }

    /// Non-blocking poll on the 60 Hz compositor loop for newly loaded/unloaded `.glmap` packs.
    pub fn poll_loader(&mut self, engine: &mut KodoEngine, now_s: f64) {
        let min_epoch = self.loader_epoch.load(Ordering::Acquire);
        let mut latest: Option<LoadedPackPayload> = None;
        if let Some(ref rx) = self.ev_rx {
            while let Ok(payload) = rx.try_recv() {
                if payload.epoch >= min_epoch {
                    latest = Some(payload);
                }
            }
        }
        if let Some(payload) = latest {
            self.apply_loaded_pack(payload, engine, now_s);
        }
    }

    fn apply_loaded_pack(
        &mut self,
        payload: LoadedPackPayload,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.pack_gen = self.pack_gen.wrapping_add(1);
        self.last_cull_key = None;
        self.has_valid_frame = false;
        match payload.store {
            Some(store) => {
                let center = payload
                    .center
                    .or_else(|| store.pack_center())
                    .unwrap_or(GeoCoord {
                        lat_deg: 0.0,
                        lon_deg: 0.0,
                    });
                gl_log!(
                    "GREENLIGHT_MAPS_PACK_ACTIVE: region={:?} version={} tiles={} center=({:.4},{:.4})",
                    payload.region,
                    store.pack_version(),
                    store.tile_count(),
                    center.lat_deg,
                    center.lon_deg
                );
                self.store = Some(store);
                engine.handle_input(
                    KodoInput::MapPackChanged {
                        loaded: true,
                        region: StackStr::from_str_trunc(&payload.region),
                        center_lat: center.lat_deg,
                        center_lon: center.lon_deg,
                    },
                    now_s,
                );
            }
            None => {
                self.store = None;
                self.viewport_frame.clear();
                engine.handle_input(
                    KodoInput::MapPackChanged {
                        loaded: false,
                        region: StackStr::new(),
                        center_lat: 0.0,
                        center_lon: 0.0,
                    },
                    now_s,
                );
            }
        }
    }

    /// Explicitly install an in-memory `TileStore` (used by unit tests & explicit CLI opt-in).
    pub fn install_store(&mut self, mut store: TileStore, engine: &mut KodoEngine, now_s: f64) {
        if let Some(&hi_z) = store.available_zooms().last() {
            let _ = store.preload_zoom(hi_z);
        }
        let region = store.region_name().to_string();
        let center = store.pack_center();
        let epoch = self.loader_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(ref rx) = self.ev_rx {
            while rx.try_recv().is_ok() {}
        }
        self.apply_loaded_pack(
            LoadedPackPayload {
                epoch,
                store: Some(store),
                region,
                center,
            },
            engine,
            now_s,
        );
    }

    pub fn request_rescan(&self) {
        let epoch = self.loader_epoch.load(Ordering::Acquire);
        if let Some(ref tx) = self.cmd_tx {
            let _ = tx.try_send(MapLoaderCmd::Rescan(epoch));
        }
    }

    pub fn request_load_pack_path(&self, path: PathBuf) {
        let epoch = self.loader_epoch.load(Ordering::Acquire);
        if let Some(ref tx) = self.cmd_tx {
            let _ = tx.try_send(MapLoaderCmd::LoadExplicitPath(path, epoch));
        }
    }

    /// Strictly opt-in HIL bench helper (`map-demo madison`); NEVER invoked automatically on boot!
    pub fn request_bench_madison_fixture(&self) {
        let epoch = self.loader_epoch.load(Ordering::Acquire);
        if let Some(ref tx) = self.cmd_tx {
            let _ = tx.try_send(MapLoaderCmd::LoadBenchMadisonFixture(epoch));
        }
    }

    /// Clear active pack & active route -> honest `"No Offline Map Installed"` empty state.
    /// Bumps the loader epoch and drains `ev_rx` so any in-flight loader payload cannot reload
    /// after clear (`#24` P2-3).
    pub fn clear_pack_and_route(
        &mut self,
        engine: &mut KodoEngine,
        now_s: f64,
    ) -> Option<HudCommand> {
        let epoch = self.loader_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(ref rx) = self.ev_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(ref tx) = self.cmd_tx {
            let _ = tx.try_send(MapLoaderCmd::UnloadPack(epoch));
        }
        let hud_clear = self.cancel_route(engine, now_s);
        self.apply_loaded_pack(
            LoadedPackPayload {
                epoch,
                store: None,
                region: String::new(),
                center: None,
            },
            engine,
            now_s,
        );
        hud_clear
    }

    #[cfg(test)]
    pub fn has_pack_loaded(&self) -> bool {
        self.store.is_some()
    }

    /// Propagate FMVSS 111 hardware Reverse engagement into `GuidanceEngine` (suppresses display
    /// wake triggers while keeping route tracking continuous).
    pub fn set_reverse_engaged(&mut self, engaged: bool) {
        self.guidance.set_reverse_engaged(engaged);
    }

    /// Synchronize `#2` CarPlay `turnByTurn` mutual exclusion with `GuidanceEngine`.
    /// Yielding to CarPlay never emits `HudCommand::ClearHud` so CarPlay's active HUD arrow stays live!
    pub fn sync_carplay_tbt_owner(
        &mut self,
        owned_by_carplay: bool,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        if owned_by_carplay == self.carplay_owns_tbt {
            return;
        }
        self.carplay_owns_tbt = owned_by_carplay;
        if owned_by_carplay {
            self.guidance.yield_turn_by_turn_to_carplay();
            self.active_route = None;
            self.route_gen = self.route_gen.wrapping_add(1);
            self.last_cull_key = None;
            engine.handle_input(
                KodoInput::MapGuidanceUpdated {
                    state: MapGuidanceUiState::YieldedToCarPlay,
                    maneuver: HudManeuver::Straight,
                    distance_to_maneuver_m: 0,
                    remaining_distance_m: 0,
                    eta_seconds: 0,
                    road_name: StackStr::new(),
                    destination_name: StackStr::new(),
                },
                now_s,
            );
        } else {
            self.guidance.reclaim_turn_by_turn_for_native();
            engine.handle_input(
                KodoInput::MapGuidanceUpdated {
                    state: MapGuidanceUiState::Idle,
                    maneuver: HudManeuver::Straight,
                    distance_to_maneuver_m: 0,
                    remaining_distance_m: 0,
                    eta_seconds: 0,
                    road_name: StackStr::new(),
                    destination_name: StackStr::new(),
                },
                now_s,
            );
        }
    }

    /// Start an active turn-by-turn route (fails closed if CarPlay currently owns `turnByTurn`!).
    pub fn start_route(
        &mut self,
        route: RoutePlan,
        engine: &mut KodoEngine,
        now_s: f64,
    ) -> Result<GuidanceUpdate, MapError> {
        let dest_name = route.destination_name.clone();
        let update = self.guidance.start_route(route.clone())?;
        self.active_route = Some(route);
        self.route_gen = self.route_gen.wrapping_add(1);
        self.last_cull_key = None;
        Self::push_guidance_to_kodo(&update, &dest_name, engine, now_s);
        Ok(update)
    }

    /// Strictly opt-in HIL bench route trigger (`map-demo route`); NEVER invoked automatically!
    pub fn start_bench_madison_sample_route(
        &mut self,
        engine: &mut KodoEngine,
        now_s: f64,
    ) -> Result<GuidanceUpdate, MapError> {
        if self.store.is_none() {
            let store = build_madison_isthmus_store(1)?;
            self.install_store(store, engine, now_s);
        }
        let route = madison_isthmus_sample_route();
        let start_pt = route.polyline[0];
        let update = self.start_route(route, engine, now_s)?;
        // Seed initial vehicle position at route start facing northeast along John Nolen Dr
        let fix = GpsFix::new(start_pt, 13.4, 34.0, 4.0, (now_s * 1000.0) as u64)?;
        let _ = self.on_gps_fix(fix, engine, now_s);
        Ok(update)
    }

    pub fn cancel_route(&mut self, engine: &mut KodoEngine, now_s: f64) -> Option<HudCommand> {
        self.active_route = None;
        self.route_gen = self.route_gen.wrapping_add(1);
        self.last_cull_key = None;
        let cmd = self.guidance.cancel_route();
        engine.handle_input(
            KodoInput::MapGuidanceUpdated {
                state: if self.carplay_owns_tbt {
                    MapGuidanceUiState::YieldedToCarPlay
                } else {
                    MapGuidanceUiState::Idle
                },
                maneuver: HudManeuver::Straight,
                distance_to_maneuver_m: 0,
                remaining_distance_m: 0,
                eta_seconds: 0,
                road_name: StackStr::new(),
                destination_name: StackStr::new(),
            },
            now_s,
        );
        cmd
    }

    /// Feed a validated live GNSS fix into both `KodoEngine` (camera follow + cursor) and
    /// `GuidanceEngine` (turn-by-turn HUD commands + `#1` Wake-for-Nav triggers).
    pub fn on_gps_fix(
        &mut self,
        fix: GpsFix,
        engine: &mut KodoEngine,
        now_s: f64,
    ) -> Option<GuidanceUpdate> {
        engine.handle_input(
            KodoInput::MapGpsFix {
                lat_deg: fix.coord.lat_deg,
                lon_deg: fix.coord.lon_deg,
                heading_deg: fix.heading_deg,
                speed_mps: fix.speed_mps,
            },
            now_s,
        );
        self.active_route.as_ref()?;
        let update = self.guidance.on_gps_fix(fix).ok()?;
        let dest_name = self
            .active_route
            .as_ref()
            .map(|r| r.destination_name.as_str())
            .unwrap_or("");
        Self::push_guidance_to_kodo(&update, dest_name, engine, now_s);
        Some(update)
    }

    pub fn on_gps_lost(&mut self, engine: &mut KodoEngine, now_s: f64) {
        engine.handle_input(KodoInput::MapGpsLost, now_s);
    }

    fn push_guidance_to_kodo(
        update: &GuidanceUpdate,
        dest_name: &str,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        engine.handle_input(
            KodoInput::MapGuidanceUpdated {
                state: map_guidance_state_to_ui(update.state),
                maneuver: update.maneuver.unwrap_or(HudManeuver::Straight),
                distance_to_maneuver_m: update.distance_to_maneuver_m,
                remaining_distance_m: update.remaining_distance_m,
                eta_seconds: update.eta_seconds,
                road_name: update
                    .road_name
                    .as_deref()
                    .map(StackStr::from_str_trunc)
                    .unwrap_or_default(),
                destination_name: StackStr::from_str_trunc(dest_name),
            },
            now_s,
        );
    }

    /// Zero-allocation 60 Hz viewport culling for `KodoRenderer::render_frame_with_map`.
    /// Returns `None` with zero CPU work whenever Maps is hidden or no `.glmap` pack is loaded.
    pub fn prepare_viewport_frame(&mut self, engine: &KodoEngine) -> Option<&ViewportFrame> {
        if engine.frame().maps_w <= 0.015 {
            return None;
        }
        let store = self.store.as_mut()?;
        let (cam, _zoom_f32) = engine.map_viewport_camera()?;
        let (lat_e7, lon_e7) = cam.center.to_e7();
        let hdg_tenth = (cam.heading_deg * 10.0).round() as i32;
        let anchor_milli = (cam.vehicle_anchor_y_frac * 1000.0).round() as u16;
        let key = (
            lat_e7,
            lon_e7,
            cam.zoom,
            hdg_tenth,
            anchor_milli,
            self.pack_gen,
            self.route_gen,
        );

        if self.has_valid_frame && self.last_cull_key == Some(key) {
            return Some(&self.viewport_frame);
        }

        let route_slice = self.active_route.as_ref().map(|r| r.polyline.as_slice());
        if cull_into_viewport(store, &cam, route_slice, &mut self.viewport_frame).is_ok() {
            self.last_cull_key = Some(key);
            self.has_valid_frame = true;
            Some(&self.viewport_frame)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
