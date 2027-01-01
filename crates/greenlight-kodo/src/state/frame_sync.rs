//! Home backdrop weight targets and 0 ms immediate / 60 Hz frame snapshot synchronization.

use greenlight_maps::{GeoCoord, PIXELS_PER_TILE, geo_to_fractional_tile};

use super::data::{HOME_ITEMS, compute_map_scale_bar};
use super::glyph::morph_glyph_into;
use super::horizon::HorizonState;
use super::pose::ComputedPoses;
use super::{
    CARPLAY_ENTER_DISSOLVE_END, KodoEngine, LifecycleOpState, MAP_ZOOM_MAX, MAP_ZOOM_MIN,
    MapFrameState, MapOrientation, REVERSE_EXIT_CARPLAY_UNBLUR_SECS, REVERSE_EXIT_HOLD_BLUR_SECS,
    REVERSE_EXIT_NATIVE_DISSOLVE_SECS, ReverseExitPhase, Screen, ease_in_out_cubic_01,
    ease_out_cubic, ease_out_cubic_01, reverse_fade_ease_out, smoothstep,
};

impl KodoEngine {
    pub(super) fn update_home_backdrop_targets(&mut self, base_screen: Screen, is_rev: bool) {
        let max_s = (HOME_ITEMS.len() - 1) as f32;
        let hs = self.springs.home_scroll.v.clamp(0.0, max_s);
        self.springs.bg_w0.target = (1.0 - hs).max(0.0);
        self.springs.bg_w1.target = (1.0 - (hs - 1.0).abs()).max(0.0);
        self.springs.bg_w2.target = (1.0 - (hs - 2.0).abs()).max(0.0);
        self.springs.bg_w3.target = (1.0 - (hs - 3.0).abs()).max(0.0);
        self.springs.bg_w4.target = (hs - 3.0).max(0.0);
        let cp_live_scroll = (1.0 - hs).max(0.0);
        let warming_passthrough = self.reverse.camera.is_warmup_active(is_rev);
        let holding_home_for_cp_idr = base_screen == Screen::CarPlay
            && self.cp_launch.transition.enter_from() == Some(Screen::Home)
            && !self.cp_launch.video_ready;
        self.springs.cp_bg_vis.target = if (base_screen == Screen::Home || holding_home_for_cp_idr)
            && self.carplay_live
            && (!is_rev || warming_passthrough)
        {
            cp_live_scroll
        } else {
            0.0
        };
        if self.home_drag.is_horizontal() && base_screen == Screen::Home && !is_rev {
            self.sync_home_drag_backdrops();
        }
    }

    pub(crate) fn sync_home_drag_backdrops(&mut self) {
        let max_s = (HOME_ITEMS.len() - 1) as f32;
        let hs = self.springs.home_scroll.v.clamp(0.0, max_s);
        let w0 = (1.0 - hs).max(0.0);
        let w1 = (1.0 - (hs - 1.0).abs()).max(0.0);
        let w2 = (1.0 - (hs - 2.0).abs()).max(0.0);
        let w3 = (1.0 - (hs - 3.0).abs()).max(0.0);
        let w4 = (hs - 3.0).max(0.0);
        let cp_vis = if self.screen == Screen::Home && self.carplay_live {
            w0
        } else {
            0.0
        };
        self.springs.bg_w0.snap(w0);
        self.springs.bg_w1.snap(w1);
        self.springs.bg_w2.snap(w2);
        self.springs.bg_w3.snap(w3);
        self.springs.bg_w4.snap(w4);
        self.springs.cp_bg_vis.snap(cp_vis);
        if self.screen == Screen::Home
            && !self.reverse.hw_engaged
            && !self.horizon.is_device_horizon_open()
            && !self.horizon.is_pairing_open()
        {
            self.vehicle_3d.snap_home_car_alpha(w3);
        }
    }

    /// Mirrors discrete and immediate fields into `self.frame` right after `handle_input()`
    /// so safety cuts (`reverse.w = 1.0`) and 1:1 touch drag positions are observable with 0ms latency.
    pub(super) fn sync_frame_immediate(&mut self) {
        let is_rev = self.screen == Screen::Reverse || self.reverse.hw_engaged;
        let awake = self.sleep.is_awake();
        self.frame.awake = awake;
        self.frame.wake = self.springs.wake.v;
        let wake_u = self.springs.wake.v.clamp(0.0, 1.0);
        self.frame.wake_reveal_u = wake_u;
        self.frame.wake_text = if awake {
            ease_out_cubic_01((wake_u - 0.46) / 0.54)
        } else {
            ((self.springs.wake.v - 0.48) / 0.50).clamp(0.0, 1.0)
        };
        self.frame.screen = self.screen;
        self.frame.prev_screen = self.prev_screen;
        self.frame.effective_day_mode = self.effective_day_mode();
        self.frame.clock.is_24h = self.is_24h_enabled();
        self.frame.ripple = self.ripple_energy;
        self.frame.cp_wave = self.cp_wave;

        self.frame.home_idx = self.home_idx;
        self.frame.home_scroll = self.springs.home_scroll.v;
        self.frame.home_scroll_vel = self.springs.home_scroll.vel;
        self.frame.dot_pos = [self.springs.dot_lead.v, self.springs.dot_trail.v];
        self.frame.bg_weights = [
            self.springs.bg_w0.v,
            self.springs.bg_w1.v,
            self.springs.bg_w2.v,
            self.springs.bg_w3.v,
            self.springs.bg_w4.v,
        ];
        self.frame.boot_auto_launch_armed = self.cp_launch.boot_auto_launch_armed;
        if self.home_drag.is_horizontal() {
            morph_glyph_into(
                &self.glyph_shapes,
                self.springs.home_scroll.v,
                &mut self.frame.glyph_a,
                &mut self.frame.glyph_b,
            );
        }

        self.frame.nav_route = self.nav_stack.top();
        self.frame.nav_depth = self.nav_stack.depth();
        self.frame.set_zone = self.set_zone;
        self.frame.set_cat_idx = self.set_cat_idx;
        self.frame.set_row_idx = self.set_row_idx;
        self.frame.set_scroll_y = self.springs.set_scroll_y.v;
        self.frame.row_screen_y = self.springs.row_y.v - self.springs.set_scroll_y.v;
        self.frame.subpage_w = self.springs.subpage_w.v;
        self.frame.set_sub_dir = if is_rev { 0 } else { self.set_sub.dir };
        self.frame.set_sub_u = if is_rev {
            1.0
        } else {
            self.set_sub.progress_u()
        };
        self.frame.set_sub_same_level = !is_rev && self.set_sub.same_level;
        self.frame.set_sub_exiting_route = if is_rev {
            None
        } else {
            self.set_sub.exiting_route
        };
        // FMVSS 111: night-driving black scrim and manual Screen Off curtain are unconditionally
        // 0.0 at 0 ms during Reverse!
        self.frame.night_scrim_alpha = if is_rev { 0.0 } else { self.night_scrim_alpha };
        self.frame.screen_curtain = if is_rev {
            0.0
        } else {
            self.screen_curtain.value()
        };

        self.sync_reverse_and_carplay_frame(is_rev);
        self.sync_pairing_and_confirm_frame(is_rev);
        self.sync_audio_and_volume_frame();
        self.sync_map_frame();
        self.sync_vehicle_and_warnings_frame(is_rev);
    }

    fn sync_reverse_and_carplay_frame(&mut self, is_rev: bool) {
        let warmup_active = self.reverse.camera.is_warmup_active(is_rev);
        let hold_black = self.reverse.cold_boot || self.reverse.had_lock_this_session;

        self.frame.reverse.w = self.springs.rev_w.v;
        self.frame.reverse.has_live_steering = self.reverse.has_live_steering;
        self.frame.reverse.camera = self.reverse.camera.to_frame_readiness(is_rev, hold_black);
        self.frame.reverse.video_alpha = if is_rev && self.reverse.camera.is_live() {
            reverse_fade_ease_out(self.reverse.camera.fade_elapsed_s())
        } else {
            0.0
        };
        self.frame.reverse.exit_phase = self.reverse.exit_phase;
        self.frame.reverse.exit_progress = match self.reverse.exit_phase {
            ReverseExitPhase::Idle => 0.0,
            ReverseExitPhase::HoldingCarPlay => {
                ease_in_out_cubic_01(self.reverse.exit_elapsed_s / REVERSE_EXIT_HOLD_BLUR_SECS)
            }
            ReverseExitPhase::UnblurringCarPlay => ease_out_cubic(
                self.reverse.exit_elapsed_s,
                REVERSE_EXIT_CARPLAY_UNBLUR_SECS,
            ),
            ReverseExitPhase::DissolvingToNative => ease_out_cubic(
                self.reverse.exit_elapsed_s,
                REVERSE_EXIT_NATIVE_DISSOLVE_SECS,
            ),
        };
        self.frame.reverse.cold_boot = is_rev && self.reverse.cold_boot;

        let (veil_a, veil_sc) = self.boot_veil.alpha_and_scale();
        self.frame.boot_veil.phase = self.boot_veil.phase();
        self.frame.boot_veil.elapsed_s = self.boot_veil.elapsed_s();
        self.frame.boot_veil.alpha = veil_a;
        self.frame.boot_veil.scale = veil_sc;

        let cp_idle_rev = self.reverse.exit_phase == ReverseExitPhase::Idle;
        self.frame.carplay.bg_vis = self.springs.cp_bg_vis.v;
        self.frame.carplay.live = self.carplay_live;
        self.frame.carplay.video_ready = self.cp_launch.video_ready;
        self.frame.carplay.pending_foreground = self.cp_launch.pending_foreground;
        self.frame.carplay.status = self.compute_carplay_link_status();
        self.frame.carplay.device_name = self.bt.carplay_device_name;
        self.frame.carplay.fault_reason = self.bt.carplay_fault.unwrap_or_default();
        self.frame.carplay.unblur = if self.screen == Screen::CarPlay && cp_idle_rev {
            self.cp_launch
                .transition
                .unblur_progress(self.cp_launch.video_ready)
        } else if is_rev && warmup_active && self.prev_screen == Screen::CarPlay {
            if self.cp_launch.video_ready { 1.0 } else { 0.0 }
        } else {
            self.springs.cp_w.v.clamp(0.0, 1.0)
        };
        let active_cp_enter_from = if self.screen == Screen::CarPlay && cp_idle_rev {
            self.cp_launch.transition.enter_from()
        } else {
            None
        };
        self.frame.carplay.enter_from = active_cp_enter_from;
        self.frame.carplay.exit_to =
            if self.screen != Screen::CarPlay && self.screen != Screen::Reverse && cp_idle_rev {
                self.cp_launch.transition.exit_to()
            } else {
                None
            };
        self.frame.carplay.enter_start_bg_vis = if active_cp_enter_from.is_some() {
            self.cp_launch.transition.start_bg_vis()
        } else {
            0.0
        };
        self.frame.carplay.enter_from_boot_veil = self.cp_launch.transition.from_boot_veil()
            && self.screen == Screen::CarPlay
            && cp_idle_rev;
        self.frame.carplay.enter_plane_alpha =
            if active_cp_enter_from.is_some() && !self.frame.carplay.enter_from_boot_veil {
                if !self.cp_launch.video_ready {
                    1.0
                } else {
                    1.0 - smoothstep(0.0, CARPLAY_ENTER_DISSOLVE_END, self.frame.carplay.unblur)
                }
            } else {
                0.0
            };
    }

    fn sync_pairing_and_confirm_frame(&mut self, is_rev: bool) {
        self.frame.pairing.standby_mode = self.bt.standby_mode;
        self.frame.pairing.standby_row_idx = self.bt.standby_row_idx;
        self.frame.pairing.standby_row_y = self.springs.standby_row_y.v;
        self.frame.pairing.session = self.bt.pairing;
        self.frame.pairing.visual_session = if is_rev {
            super::BtPairingSession::Idle
        } else {
            self.bt
                .pairing_dismiss
                .latched_session()
                .unwrap_or(self.bt.pairing)
        };
        self.frame.pairing.adapter_name = self.bt.adapter_name;

        // Spatial Device Horizon & Settings inline phone expansion (0 ms Reverse suppressed!)
        self.frame.pairing.horizon = if is_rev {
            HorizonState::Closed
        } else {
            self.horizon
        };
        self.frame.pairing.dive_s = if is_rev { 0.0 } else { self.springs.dive_s.v };
        self.frame.pairing.dev_idx = self.dev_idx;
        self.frame.pairing.dev_pos_s = self.springs.dev_pos_s.v;
        self.frame.pairing.morph_s = if is_rev {
            0.0
        } else {
            self.springs.pairing_morph_s.v
        };
        self.frame.pairing.can_down_bump_devices = self.can_down_bump_devices();
        self.frame.pairing.just_paired_hint = self.bt.just_paired_hint;

        self.frame.expanded_phone_idx = if is_rev {
            None
        } else {
            self.bt.expanded_phone_idx
        };
        self.frame.phone_expand_s = if is_rev {
            0.0
        } else {
            self.springs.phone_expand_s.v
        };
        self.frame.phone_inline_action = self.bt.phone_inline_action;
        self.frame.phone_inline_action_s = self.springs.phone_inline_action_s.v;

        // FMVSS 111: Confirmation overlay, first-boot USB notice & Step-3 op overlay are
        // unconditionally suppressed at 0 ms during Reverse!
        self.frame.confirm.active = if is_rev { None } else { self.modals.active() };
        self.frame.confirm.w = if is_rev {
            0.0
        } else {
            self.springs.confirm_w.v
        };
        let effective_visual = if is_rev {
            None
        } else {
            self.modals.effective_visual(self.springs.confirm_w.v)
        };
        self.frame.confirm.visual = effective_visual;
        self.frame.confirm.committed_idx = if is_rev || effective_visual.is_none() {
            None
        } else {
            self.modals.committed_idx()
        };
        self.frame.confirm.focus_right = self.modals.focus_right();
        self.frame.confirm.focus_idx = self.modals.focus_idx();
        self.frame.confirm.focus_y = self.springs.confirm_focus_y.v;
        self.frame.confirm.focus_vel = self.springs.confirm_focus_y.vel;
        self.frame.confirm.danger = if is_rev {
            0.0
        } else {
            self.springs.confirm_danger.v.clamp(0.0, 1.0)
        };
        self.frame.confirm.first_boot_notice_visible = !is_rev
            && self.lifecycle.first_boot_usb_notice
            && matches!(self.lifecycle.op_state, LifecycleOpState::Idle)
            && self.effective_vol_alpha() < 0.05
            && self.springs.confirm_w.v < 0.05
            && self.springs.cp_w.v < 0.5;
        self.frame.status_notice = self.status_notice;
        self.frame.lifecycle = self.lifecycle;
        self.frame.lifecycle_op_visible = if is_rev {
            LifecycleOpState::Idle
        } else {
            self.lifecycle.op_state
        };
    }

    fn sync_audio_and_volume_frame(&mut self) {
        self.frame.audio.source = self.audio.source;
        self.frame.audio.usb_drive_state = self.audio.usb_drive_state;
        self.frame.audio.fm_tuner_available = self.audio.fm_tuner_available;
        self.frame.audio.fm_mode = self.audio.fm_mode;
        self.frame.audio.preset_idx = self.audio.preset_idx;
        self.frame.audio.tuned_freq = self.audio.tuned_freq;
        self.frame.audio.usb_idx = self.audio.usb_idx;
        self.frame.audio.usb_playing = self.audio.usb_playing;
        self.frame.audio.usb_pos_s = self
            .usb_tracks
            .get(self.audio.usb_idx)
            .map(|t| t.pos_s)
            .unwrap_or(0.0);

        let cur_vol_stream = self.current_vol_hud_stream();
        let is_muted = self.current_vol_hud_muted(cur_vol_stream);
        self.frame.volume.phase = self.vol.phase;
        self.frame.volume.anim_t = self.vol.anim_t;
        self.frame.volume.alpha = self.effective_vol_alpha();
        self.frame.volume.remembered_norm = self.current_vol_hud_remembered_norm(cur_vol_stream);
        self.frame.volume.stream = cur_vol_stream;
        self.frame.volume.muted = is_muted;
        self.frame.volume.music_muted = self.vol.music_muted;
        self.frame.volume.level = if is_muted {
            0
        } else {
            self.current_vol_hud_level(cur_vol_stream)
        };
        self.frame.volume.impulse = self.vol.impulse;
        self.frame.volume.active_call_secs = if self.live_mode {
            self.vol.external_call_secs
        } else {
            self.vol
                .external_call_secs
                .or_else(|| self.vol.call_elapsed_s.map(|s| s as u32))
        };
    }

    fn sync_map_frame(&mut self) {
        let (cam_lat, cam_lon) = if self.map.panned {
            (self.map.pan_lat, self.map.pan_lon)
        } else if self.map.gps_valid {
            (self.map.vehicle_lat, self.map.vehicle_lon)
        } else {
            (self.map.pack_center_lat, self.map.pack_center_lon)
        };
        let zoom_f32 = self.springs.map_zoom.v.clamp(MAP_ZOOM_MIN, MAP_ZOOM_MAX);
        let cam_hdg = if self.map.gps_valid {
            self.map.heading_smoothed_deg
        } else {
            0.0
        };
        let anchor_y_frac = if self.map.gps_valid
            && !self.map.panned
            && self.map.orientation == MapOrientation::HeadingUp
        {
            0.68
        } else {
            0.50
        };
        let (veh_sx, veh_sy) = if self.map.gps_valid {
            if !self.map.panned {
                (400.0f32, 480.0 * anchor_y_frac)
            } else {
                let z_u8 = zoom_f32.floor() as u8;
                let px_per_tile =
                    PIXELS_PER_TILE * 2.0_f64.powf(f64::from(zoom_f32) - f64::from(z_u8));
                let cam_c = GeoCoord::new(cam_lat, cam_lon).unwrap_or(GeoCoord {
                    lat_deg: 0.0,
                    lon_deg: 0.0,
                });
                let veh_c =
                    GeoCoord::new(self.map.vehicle_lat, self.map.vehicle_lon).unwrap_or(cam_c);
                let (cfx, cfy) = geo_to_fractional_tile(cam_c, z_u8);
                let (vfx, vfy) = geo_to_fractional_tile(veh_c, z_u8);
                let wx = (vfx - cfx) * px_per_tile;
                let wy = (vfy - cfy) * px_per_tile;
                let theta = -f64::from(cam_hdg).to_radians();
                let (st, ct) = theta.sin_cos();
                let rx = wx * ct - wy * st;
                let ry = wx * st + wy * ct;
                (
                    (400.0 + rx) as f32,
                    (480.0 * f64::from(anchor_y_frac) + ry) as f32,
                )
            }
        } else {
            (400.0, 326.4)
        };
        let (scale_px, scale_lbl) = compute_map_scale_bar(cam_lat, zoom_f32);
        self.frame.map = MapFrameState {
            pack_loaded: self.map.pack_loaded,
            pack_region: self.map.pack_region,
            gps_valid: self.map.gps_valid,
            panned: self.map.panned,
            recenter_w: self.springs.map_recenter_w.v,
            orientation: self.map.orientation,
            camera_lat: cam_lat,
            camera_lon: cam_lon,
            camera_zoom_f32: zoom_f32,
            camera_heading_deg: cam_hdg,
            anchor_y_frac,
            show_vehicle_cursor: self.map.pack_loaded && self.map.gps_valid,
            vehicle_screen_x: veh_sx,
            vehicle_screen_y: veh_sy,
            vehicle_rel_heading_deg: (self.map.vehicle_heading_deg - cam_hdg).rem_euclid(360.0),
            scale_bar_px: scale_px,
            scale_bar_label: scale_lbl,
            guidance_state: self.map.guidance_state,
            maneuver: self.map.maneuver,
            distance_to_maneuver_m: self.map.distance_to_maneuver_m,
            remaining_distance_m: self.map.remaining_distance_m,
            eta_seconds: self.map.eta_seconds,
            road_name: self.map.road_name,
            destination_name: self.map.destination_name,
        };
    }

    fn sync_vehicle_and_warnings_frame(&mut self, is_rev: bool) {
        self.reconcile_economy_focus();
        self.frame.vehicle.tab = self.vehicle_app.tab;
        self.frame.vehicle.zone = self.vehicle_app.zone;
        self.frame.vehicle.action_idx = self.vehicle_app.action_idx;
        self.frame.vehicle.tab_x = self.springs.vehicle_tab_x.v;
        self.frame.vehicle.cap_s = self.springs.vehicle_cap_s.v;
        self.frame.vehicle.regen_glow = self.springs.vehicle_regen_glow.v;
        self.frame.vehicle.supply_glow = self.springs.vehicle_supply_glow.v;
        self.frame.vehicle.ieloop_equipped = self.vehicle_app.tel.ieloop_equipped();
        self.frame.vehicle.eco_chart_view = self.vehicle_app.eco_chart_view;
        self.frame.vehicle.fuel_unit = self.vehicle_app.tel.fuel_unit(&self.vehicle_state);
        self.frame.vehicle.maint_focus_row = self
            .vehicle_app
            .maint_focus_row
            .min(crate::layout::VEHICLE_MAINT_ROW_COUNT - 1);
        self.frame.vehicle.maint_editing = self.vehicle_app.maint_editing;
        self.frame.vehicle.maint_edit_row = self.vehicle_app.maint_edit_row;
        self.frame.vehicle.maint_adjusting = self.vehicle_app.maint_adjusting;
        self.frame.vehicle.maint_reset_wave = self.vehicle_app.maint_reset_wave;
        self.frame.vehicle.tel = self.vehicle_app.tel;
        self.frame.vehicle.imperial = self.vehicle_app.tel.is_imperial_units(&self.vehicle_state);
        let keep_outgoing = self.carplay_keep_outgoing();
        let scene = self.effective_vehicle_3d_scene(self.screen, keep_outgoing, is_rev);
        let on_maint_scene = matches!(
            scene,
            super::vehicle_3d::Vehicle3dTargetScene::MaintOil
                | super::vehicle_3d::Vehicle3dTargetScene::MaintTires
                | super::vehicle_3d::Vehicle3dTargetScene::MaintScheduled
                | super::vehicle_3d::Vehicle3dTargetScene::MaintWarnings { .. }
        );
        let on_scheduled = matches!(
            scene,
            super::vehicle_3d::Vehicle3dTargetScene::MaintScheduled
        );
        self.frame.vehicle_3d = self.vehicle_3d.snapshot(
            is_rev,
            on_maint_scene,
            on_scheduled,
            self.vehicle_app.maint_reset_wave,
        );
        self.frame.warnings = self.warnings.snapshot();
    }

    pub(super) fn sync_frame_from_state(&mut self, poses: ComputedPoses, audio_rms: f32) {
        self.sync_frame_immediate();

        self.frame.screen_w = [
            self.springs.home_w.v,
            self.springs.set_w.v,
            self.springs.fm_w.v,
        ];
        self.frame.maps_w = self.springs.maps_w.v;
        self.frame.vehicle_w = self.springs.vehicle_w.v;
        self.frame.standby_w = self.springs.standby_w.v;
        self.frame.carplay.w = self.springs.cp_w.v;
        self.frame.day_w = self.springs.day_w.v;
        self.frame.reverse.steer_deg = self.springs.steer.v;

        self.frame.cam_z = self.springs.cam_z.v;
        self.frame.cam_vel = self.springs.cam_z.vel;
        self.frame.cam_pose = [
            self.springs.cam_roll.v,
            self.springs.cam_yaw.v,
            self.springs.cam_pitch.v,
            poses.motion,
        ];
        self.frame.col_a = [
            self.springs.c_ar.v,
            self.springs.c_ag.v,
            self.springs.c_ab.v,
        ];
        self.frame.col_b = [
            self.springs.c_br.v,
            self.springs.c_bg.v,
            self.springs.c_bb.v,
        ];

        self.frame.pose_cp = poses.cp;
        self.frame.pose_home = poses.home;
        self.frame.pose_set_rail = poses.set_rail;
        self.frame.pose_set_pane = poses.set_pane;
        self.frame.pose_fm = poses.fm;
        self.frame.pose_maps = poses.maps;
        self.frame.pose_vehicle = poses.vehicle;
        self.frame.pose_standby = poses.standby;

        self.frame.focus_pos = [self.springs.focus_x.v, self.springs.focus_y.v];

        // 48-point twin-contour morphing focal glyph (zero alloc)
        morph_glyph_into(
            &self.glyph_shapes,
            self.springs.home_scroll.v,
            &mut self.frame.glyph_a,
            &mut self.frame.glyph_b,
        );

        // Settings scroll metadata
        let set_layout = self.settings_list_layout();
        let row_count = self.active_settings_rows().len();
        let max_scroll_px = ((row_count.saturating_sub(set_layout.visible_rows) as f32)
            * set_layout.row_pitch)
            .max(1.0);
        let scroll_frac = (self.springs.set_scroll_y.v / max_scroll_px).clamp(0.0, 1.0);
        let track_top = set_layout.scroll_track_top;
        let track_span = (set_layout.scroll_track_bot - set_layout.scroll_track_top).max(40.0);
        let thumb_len = (track_span
            * ((set_layout.visible_rows as f32) / (row_count.max(1) as f32)).min(1.0))
        .max(40.0);
        let thumb_top = track_top + scroll_frac * (track_span - thumb_len);
        let last_sep_max_y =
            (((row_count as isize - 1) as f32) * set_layout.row_pitch - 14.0).max(0.0);

        self.frame.cat_x = self.springs.cat_x.v;
        self.frame.set_scroll_meta = [
            self.springs.set_scroll_y.v,
            last_sep_max_y,
            thumb_top,
            thumb_top + thumb_len,
        ];
        self.frame.scroll_vis = self.springs.scroll_vis.v;
        self.frame.rail_act = self.springs.rail_act.v;
        self.frame.adjust_w = self.springs.adjust_w.v;
        self.frame.takeover_w = self.springs.takeover_w.v;
        self.frame.slider_norm = self.springs.slider_norm.v;

        // FM / USB
        self.frame.audio.usb_w = self.springs.usb_w.v;
        self.frame.audio.fm_needle_x = self.springs.fm_needle_x.v;
        self.frame.audio.fm_preset_x = self.springs.fm_preset_x.v;
        self.frame.audio.fm_fine_w = self.springs.fm_fine_w.v;
        self.frame.audio.fm_energy = self.springs.fm_energy.v;
        self.frame.audio.audio_rms = audio_rms;

        // Volume (Concept #7 Sculpted Right Crescent)
        self.frame.volume.phase = self.vol.phase;
        self.frame.volume.anim_t = self.vol.anim_t;
        self.frame.volume.alpha = self.effective_vol_alpha();
        self.frame.volume.norm = self.springs.vol_norm.v;
        self.frame.volume.energy = self.springs.vol_energy.v;
        self.frame.volume.wave_pulse = self.springs.vol_wave_pulse.v;
        self.frame.volume.mute_s = self.springs.vol_mute_s.v;
        self.frame.volume.pearl_w = self.springs.vol_pearl_w.v;
        self.frame.volume.label_w = self.springs.vol_label_w.v;
        self.frame.volume.rgb = [
            self.springs.vol_cr.v,
            self.springs.vol_cg.v,
            self.springs.vol_cb.v,
        ];
    }
}
