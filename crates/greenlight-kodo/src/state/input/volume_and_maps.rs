//! Map pack / GNSS updates and Layer-1 `EvtVolumeUi` synchronization handlers.

use super::super::{
    AudioStream, GeoCoord, HudManeuver, KodoEngine, MAP_ZOOM_DEFAULT_DRIVING,
    MAP_ZOOM_DEFAULT_OVERVIEW, MAP_ZOOM_MAX, MAP_ZOOM_MIN, MapGuidanceUiState, MapOrientation,
    StackStr, VolHudDisplaySnapshot, VolHudPhase,
};

impl KodoEngine {
    pub(super) fn handle_map_pack_changed(
        &mut self,
        loaded: bool,
        region: StackStr<48>,
        center_lat: f64,
        center_lon: f64,
    ) {
        let was_loaded = self.map.pack_loaded;
        self.map.pack_loaded = loaded;
        self.map.pack_region = if loaded { region } else { StackStr::new() };
        if loaded {
            if let Some(c) = GeoCoord::new(center_lat, center_lon) {
                self.map.pack_center_lat = c.lat_deg;
                self.map.pack_center_lon = c.lon_deg;
            }
            if !was_loaded && !self.map.gps_valid {
                // Honest No-GPS overview zoom (z=12) centered on real pack bounds
                self.springs.map_zoom.snap(MAP_ZOOM_DEFAULT_OVERVIEW);
                self.map.panned = false;
                self.map.pan_vx_px = 0.0;
                self.map.pan_vy_px = 0.0;
            }
        } else {
            self.map.panned = false;
            self.map.pan_vx_px = 0.0;
            self.map.pan_vy_px = 0.0;
        }
    }

    pub(super) fn handle_map_gps_fix(
        &mut self,
        lat_deg: f64,
        lon_deg: f64,
        heading_deg: f32,
        speed_mps: f32,
    ) {
        let Some(c) = GeoCoord::new(lat_deg, lon_deg) else {
            return;
        };
        let was_valid = self.map.gps_valid;
        self.map.gps_valid = true;
        self.map.vehicle_lat = c.lat_deg;
        self.map.vehicle_lon = c.lon_deg;
        if heading_deg.is_finite() {
            self.map.vehicle_heading_deg = heading_deg.rem_euclid(360.0);
        }
        if speed_mps.is_finite() {
            self.map.vehicle_speed_mps = speed_mps.clamp(0.0, 120.0);
        }
        if !was_valid {
            // First GPS lock: glide smoothly into driving zoom (z=15) & vehicle heading
            self.springs.map_zoom.target = MAP_ZOOM_DEFAULT_DRIVING;
            if self.map.orientation == MapOrientation::HeadingUp {
                self.map.heading_smoothed_deg = self.map.vehicle_heading_deg;
            }
        }
    }

    pub(super) fn handle_map_gps_lost(&mut self) {
        self.map.gps_valid = false;
        self.map.vehicle_speed_mps = 0.0;
        if !self.map.panned {
            self.springs.map_zoom.target = MAP_ZOOM_DEFAULT_OVERVIEW;
        }
    }

    pub(super) fn handle_map_guidance_updated(
        &mut self,
        state: MapGuidanceUiState,
        maneuver: HudManeuver,
        distance_to_maneuver_m: u32,
        remaining_distance_m: u32,
        eta_seconds: u32,
        road_name: StackStr<48>,
        destination_name: StackStr<48>,
    ) {
        self.map.guidance_state = state;
        self.map.maneuver = maneuver;
        self.map.distance_to_maneuver_m = distance_to_maneuver_m;
        self.map.remaining_distance_m = remaining_distance_m;
        self.map.eta_seconds = eta_seconds;
        self.map.road_name = road_name;
        self.map.destination_name = destination_name;
    }

    pub(super) fn handle_map_set_zoom(&mut self, z: f32) {
        if z.is_finite() {
            self.springs.map_zoom.target = z.clamp(MAP_ZOOM_MIN, MAP_ZOOM_MAX);
        }
    }

    /// Apply a semantic, L1-deglitched `VolumeUiEvent` from `mzdd` (`EvtVolumeUi`).
    ///
    /// Honors BOTH `display_stream` and `latched_stream` explicitly:
    /// - Always updates `self.vol.music_muted` and `self.vol.active_stream = latched_stream`.
    /// - When the HUD is already open and latched on `Nav`/`Phone` and a Music-only `UserMute`
    ///   arrives (`is_user_mute && latched_stream != display_stream`), updates `self.vol.music_muted`
    ///   (rendering the subtle muted-speaker badge) and refreshes the hold timer WITHOUT jumping
    ///   the open slider away from `latched_stream`.
    /// - When `show_overlay == false` (boot settle / `0x019b` double-burst / silent sync), updates
    ///   the background cache and snaps hidden springs with ZERO overlay popup.
    pub(super) fn apply_volume_ui_sync(
        &mut self,
        display_stream: AudioStream,
        latched_stream: AudioStream,
        level: u8,
        music_muted: bool,
        show_overlay: bool,
        is_user_mute: bool,
    ) {
        let clamped = level.min(40);
        let prev_music_muted = self.vol.music_muted;
        let prev_hud_stream = self.current_vol_hud_stream();
        let prev_level =
            if display_stream == AudioStream::Music && prev_music_muted && self.vol.music == 0 {
                self.vol.remembered_music
            } else {
                self.stream_volume(display_stream)
            };
        let prev_muted =
            display_stream == AudioStream::Music && (prev_music_muted || self.vol.music == 0);
        let was_hidden = self.vol.phase == VolHudPhase::Hidden;

        self.vol.music_muted = music_muted;
        self.vol.active_stream = latched_stream;
        match display_stream {
            AudioStream::Music => {
                self.vol.music = clamped;
                if clamped > 0 || !music_muted {
                    self.vol.remembered_music = clamped;
                }
            }
            AudioStream::Nav => self.vol.nav = clamped,
            AudioStream::Phone => self.vol.phone = clamped,
        }

        let target_norm = self.current_vol_remembered_norm(display_stream);
        let now_muted =
            display_stream == AudioStream::Music && (self.vol.music_muted || self.vol.music == 0);

        if show_overlay {
            if !was_hidden
                && is_user_mute
                && latched_stream != display_stream
                && prev_hud_stream == latched_stream
            {
                // Nav/Phone HUD is open and latched; keep slider locked on `latched_stream`
                // while `self.vol.music_muted` updates the muted-music badge cleanly!
                self.vol.hud_stream = Some(latched_stream);
                self.vol.latched_stream = Some(latched_stream);
                self.wake_vol_hud(0, false);
                return;
            }

            let stream_changed = !was_hidden && prev_hud_stream != display_stream;
            self.vol.hud_stream = Some(display_stream);
            self.vol.latched_stream = Some(latched_stream);
            self.vol.hud_display = Some(VolHudDisplaySnapshot {
                level: if now_muted { 0 } else { clamped },
                remembered_norm: target_norm,
                muted: now_muted,
            });
            if was_hidden || stream_changed {
                let start_norm = if stream_changed
                    || is_user_mute
                    || (clamped as i32 - prev_level as i32).abs() > 3
                {
                    target_norm
                } else {
                    (prev_level.min(40) as f32) / 40.0
                };
                self.springs.vol_norm.snap(start_norm);
                self.springs
                    .vol_mute_s
                    .snap(if prev_muted { 1.0 } else { 0.0 });
            }
            let dir = if now_muted != prev_muted {
                if now_muted { -1 } else { 1 }
            } else if clamped >= prev_level {
                1
            } else {
                -1
            };
            self.springs.vol_norm.target = target_norm;
            self.springs.vol_mute_s.target = if now_muted { 1.0 } else { 0.0 };
            self.wake_vol_hud(dir, now_muted);
        } else if was_hidden {
            let cur_stream = self.current_vol_hud_stream();
            if cur_stream == display_stream {
                self.springs.vol_norm.snap(target_norm);
                self.springs
                    .vol_mute_s
                    .snap(if now_muted { 1.0 } else { 0.0 });
            } else if cur_stream == latched_stream {
                let latched_norm = self.current_vol_remembered_norm(latched_stream);
                let latched_muted = latched_stream == AudioStream::Music
                    && (self.vol.music_muted || self.vol.music == 0);
                self.springs.vol_norm.snap(latched_norm);
                self.springs
                    .vol_mute_s
                    .snap(if latched_muted { 1.0 } else { 0.0 });
            }
        }
    }
}
