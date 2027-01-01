//! Per-frame Maps/Settings scroll inertia, Vehicle kinematics, Audio RMS, and focus/palette targets.

use crate::layout::SettingsListLayout;

use super::super::{
    AudioSource, FmMode, IeloopElectricalState, KodoAction, KodoEngine, MapOrientation, NavRoute,
    Screen, SettingsZone, StandbyMode, Vehicle3dStepInput, Vehicle3dTargetScene, VehicleTab,
    VehicleZone, freq_to_x, preset_center_x, station_for_freq,
};

impl KodoEngine {
    pub(super) fn step_maps_and_settings_inertia(
        &mut self,
        dt: f32,
        set_layout: SettingsListLayout,
        set_dragging: bool,
    ) {
        // Smooth shortest-arc heading tracking & iOS inertial map pan deceleration (#24)
        let target_hdg = if self.map.gps_valid && self.map.orientation == MapOrientation::HeadingUp
        {
            self.map.vehicle_heading_deg
        } else {
            0.0
        };
        let mut hdg_diff = (target_hdg - self.map.heading_smoothed_deg).rem_euclid(360.0);
        if hdg_diff > 180.0 {
            hdg_diff -= 360.0;
        }
        let hdg_alpha = 1.0 - (-10.0 * dt).exp();
        self.map.heading_smoothed_deg =
            (self.map.heading_smoothed_deg + hdg_diff * hdg_alpha).rem_euclid(360.0);

        if self.screen == Screen::Maps
            && !self.map.dragging
            && self.map.pack_loaded
            && (self.map.pan_vx_px.abs() > 4.0 || self.map.pan_vy_px.abs() > 4.0)
        {
            let step_dx = self.map.pan_vx_px * dt;
            let step_dy = self.map.pan_vy_px * dt;
            self.apply_map_pan_screen_delta(step_dx, step_dy);
            let decay = (-5.5 * dt).exp();
            self.map.pan_vx_px *= decay;
            self.map.pan_vy_px *= decay;
        } else if !self.map.dragging || self.screen != Screen::Maps {
            self.map.dragging = false;
            self.map.pan_vx_px = 0.0;
            self.map.pan_vy_px = 0.0;
        }

        // True iOS exponential touch-scroll coast for Settings (`v(t) = v0 * exp(-6.5 * dt)`):
        // glides cleanly to rest with zero forced row-snap jump, and cushions into the
        // `set_scroll_y` rubber-band spring if coasting past top (`0`) or bottom (`max_px`).
        const SET_SCROLL_DECAY: f32 = 6.5;
        const SET_SCROLL_STOP_VY: f32 = 12.0;
        if self.screen == Screen::Settings
            && !set_dragging
            && self.set_scroll_inertia_vy.abs() >= SET_SCROLL_STOP_VY
        {
            let row_len = self.active_settings_rows().len();
            let max_top = row_len.saturating_sub(set_layout.visible_rows);
            let max_px = (max_top as f32) * set_layout.row_pitch;
            let next_y = self.springs.set_scroll_y.v + self.set_scroll_inertia_vy * dt;
            if next_y < 0.0 || next_y > max_px {
                let edge_y = next_y.clamp(0.0, max_px);
                self.springs.set_scroll_y.v = next_y;
                self.springs.set_scroll_y.target = edge_y;
                self.springs.set_scroll_y.vel = self.set_scroll_inertia_vy * 0.35;
                self.set_scroll_idx = if edge_y <= 0.0 { 0 } else { max_top };
                self.set_scroll_inertia_vy = 0.0;
            } else {
                self.springs.set_scroll_y.snap(next_y);
                self.set_scroll_idx = ((next_y / set_layout.row_pitch).round() as isize)
                    .clamp(0, max_top as isize) as usize;
                self.set_scroll_inertia_vy *= (-SET_SCROLL_DECAY * dt).exp();
                if self.set_scroll_inertia_vy.abs() < SET_SCROLL_STOP_VY {
                    self.set_scroll_inertia_vy = 0.0;
                }
            }
        } else if !set_dragging || self.screen != Screen::Settings {
            self.set_scroll_inertia_vy = 0.0;
        }
    }

    pub(super) fn step_vehicle_kinematics(&mut self, dt: f32) {
        // Native Vehicle App live energy integration, stability filter, skyline & slow whisper kinematics
        let raw_elec_state = self.vehicle_app.tel.electrical_state();
        let raw_regen_w = if raw_elec_state == IeloopElectricalState::Regenerating {
            self.vehicle_app.tel.regen_watts()
        } else {
            self.vehicle_app.tel.regen_watts().map(|_| 0)
        };
        if let Some(regen_w) = raw_regen_w
            && regen_w > 0
        {
            self.vehicle_app.tel.regen_wh_accum += (f32::from(regen_w) * dt) / 3600.0;
        }
        let raw_load_w = self.vehicle_app.tel.elec_load_watts();
        let raw_cap_pct = self.vehicle_app.tel.usable_cap_frac().map(|f| f * 100.0);
        let raw_bus_v = self.vehicle_app.tel.bus_volts();
        let raw_cap_v = self.vehicle_app.tel.cap_volts();
        let raw_batt_soc_pct = self
            .vehicle_app
            .tel
            .batt_soc_pct_x10()
            .map(|v| f32::from(v) * 0.1);
        self.vehicle_app.tel.stability.step(
            dt,
            raw_load_w,
            raw_cap_pct,
            raw_bus_v,
            raw_cap_v,
            raw_regen_w,
        );
        self.vehicle_app
            .tel
            .stability
            .step_batt_soc(dt, raw_batt_soc_pct);
        let elec_state = self
            .vehicle_app
            .tel
            .stability
            .step_electrical_state(dt, raw_elec_state);
        let speed_kph_x10_now = self.vehicle_app.tel.speed_kph_x10;
        let pt_now = self.vehicle_app.tel.powertrain;
        let eco_now = self.vehicle_app.tel.eco;
        self.vehicle_app
            .tel
            .skyline
            .step(dt, speed_kph_x10_now, raw_regen_w, &pt_now, &eco_now);
        let eco_unit = self.vehicle_app.tel.fuel_unit(&self.vehicle_state);
        self.vehicle_app.tel.step_economy_smoothing(dt, eco_unit);
        self.reconcile_economy_focus();

        let speed_mps = f32::from(self.vehicle_app.tel.speed_kph_x10) / 36.0;
        if speed_mps > 0.05 {
            // Smooth asymptotic anti-alias wheel spin cap (prevents 60 fps wagon-wheel strobe on
            // 10-spoke wheels while road_scroll_px and motion_blur still scale with real speed).
            let omega_visual = crate::state::vehicle::ieloop_visual_wheel_omega(speed_mps);
            self.vehicle_app.tel.wheel_angle_rad = (self.vehicle_app.tel.wheel_angle_rad
                + omega_visual * dt)
                .rem_euclid(core::f32::consts::TAU);
            self.vehicle_app.tel.road_scroll_px = (self.vehicle_app.tel.road_scroll_px
                + (speed_mps * 22.0).min(520.0) * dt)
                .rem_euclid(128.0);
        }
        let regen_active = elec_state == IeloopElectricalState::Regenerating;
        let supply_active = elec_state == IeloopElectricalState::CapacitorSupply;
        // Whisper-subtle v3.0 pulse drift: steady/bypass 24 px/s, regen 28 + 14 * regen_kw px/s
        if regen_active {
            let regen_kw = (f32::from(raw_regen_w.unwrap_or(800)) / 1000.0).clamp(0.0, 5.0);
            let regen_rate = 28.0 + 14.0 * regen_kw;
            self.vehicle_app.tel.regen_flow_px =
                (self.vehicle_app.tel.regen_flow_px + regen_rate * dt).rem_euclid(1000.0);
        }
        if supply_active
            || regen_active
            || matches!(elec_state, IeloopElectricalState::Direct12V(_))
        {
            self.vehicle_app.tel.supply_flow_px =
                (self.vehicle_app.tel.supply_flow_px + 24.0 * dt).rem_euclid(1000.0);
        }
        if self.vehicle_app.maint_reset_wave > 0.0 {
            self.vehicle_app.maint_reset_wave =
                (self.vehicle_app.maint_reset_wave - dt * 1.15).max(0.0);
        }
        self.springs.vehicle_cap_s.target = self
            .vehicle_app
            .tel
            .stability
            .display_cap_frac()
            .or_else(|| self.vehicle_app.tel.usable_cap_frac())
            .unwrap_or(0.0);
        self.springs.vehicle_regen_glow.target = if regen_active { 1.0 } else { 0.0 };
        self.springs.vehicle_supply_glow.target = if supply_active { 1.0 } else { 0.0 };
    }

    pub(in crate::state) fn resolve_native_vehicle_3d_scene(
        &self,
        screen: Screen,
    ) -> Vehicle3dTargetScene {
        match screen {
            Screen::Home => {
                let horizon_open =
                    self.horizon.is_device_horizon_open() || self.horizon.is_pairing_open();
                if horizon_open {
                    Vehicle3dTargetScene::Hidden
                } else {
                    Vehicle3dTargetScene::Home {
                        vehicle_bg_w: self.springs.bg_w3.v,
                    }
                }
            }
            Screen::Vehicle => {
                let in_warnings_subpage = matches!(
                    self.nav_stack.top(),
                    NavRoute::VehicleWarningsList | NavRoute::VehicleWarningDetail(_)
                );
                if in_warnings_subpage {
                    Vehicle3dTargetScene::Economy
                } else {
                    let active_tab = if !self.vehicle_has_ieloop()
                        && self.vehicle_app.tab == VehicleTab::IEloop
                    {
                        VehicleTab::Maintenance
                    } else {
                        self.vehicle_app.tab
                    };
                    match active_tab {
                        VehicleTab::IEloop => Vehicle3dTargetScene::IEloop {
                            regen_active: self.springs.vehicle_regen_glow.target > 0.5,
                        },
                        VehicleTab::Maintenance => match self.vehicle_app.maint_focus_row.min(3) {
                            0 => Vehicle3dTargetScene::MaintOil,
                            1 => Vehicle3dTargetScene::MaintTires,
                            2 => Vehicle3dTargetScene::MaintScheduled,
                            _ => Vehicle3dTargetScene::MaintWarnings {
                                active_warning_count: self.warnings.active_mask.count_ones()
                                    as usize,
                            },
                        },
                        VehicleTab::Economy => Vehicle3dTargetScene::Economy,
                    }
                }
            }
            Screen::CarPlay
            | Screen::Fm
            | Screen::Maps
            | Screen::Settings
            | Screen::CarPlayStandby
            | Screen::Reverse => Vehicle3dTargetScene::Hidden,
        }
    }

    pub(in crate::state) fn effective_vehicle_3d_scene(
        &self,
        base_screen: Screen,
        keep_outgoing: Option<Screen>,
        is_rev: bool,
    ) -> Vehicle3dTargetScene {
        if is_rev {
            return Vehicle3dTargetScene::Reverse;
        }
        if base_screen != Screen::CarPlay {
            return self.resolve_native_vehicle_3d_scene(base_screen);
        }
        if keep_outgoing.is_none() {
            return Vehicle3dTargetScene::Hidden;
        }
        match self.cp_launch.enter_vehicle_3d_scene {
            Some(Vehicle3dTargetScene::Home { .. }) => Vehicle3dTargetScene::Home {
                vehicle_bg_w: self.springs.bg_w3.v,
            },
            Some(Vehicle3dTargetScene::IEloop { .. }) => Vehicle3dTargetScene::IEloop {
                regen_active: self.springs.vehicle_regen_glow.target > 0.5,
            },
            Some(Vehicle3dTargetScene::MaintWarnings { .. }) => {
                Vehicle3dTargetScene::MaintWarnings {
                    active_warning_count: self.warnings.active_mask.count_ones() as usize,
                }
            }
            Some(other) => other,
            None => Vehicle3dTargetScene::Hidden,
        }
    }

    pub(super) fn step_vehicle_3d_rig(
        &mut self,
        dt: f32,
        t_sec: f32,
        base_screen: Screen,
        keep_outgoing: Option<Screen>,
        is_rev: bool,
    ) {
        let scene = self.effective_vehicle_3d_scene(base_screen, keep_outgoing, is_rev);

        let maint_orbit_ctx = if matches!(
            scene,
            Vehicle3dTargetScene::MaintOil
                | Vehicle3dTargetScene::MaintTires
                | Vehicle3dTargetScene::MaintScheduled
                | Vehicle3dTargetScene::MaintWarnings { .. }
        ) {
            Some((
                self.vehicle_app.maint_focus_row.min(3) as u8,
                self.vehicle_app.maint_editing,
            ))
        } else {
            None
        };
        let speed_mps = f32::from(self.vehicle_app.tel.speed_kph_x10) / 36.0;
        let lamps = self.vehicle_app.tel.exterior_lamp_targets();
        self.vehicle_3d.step(Vehicle3dStepInput {
            dt,
            time_s: t_sec,
            scene,
            maint_orbit_ctx,
            speed_mps,
            lamps,
        });
    }

    pub(super) fn update_settings_spring_targets(
        &mut self,
        set_layout: SettingsListLayout,
        set_dragging: bool,
    ) -> Option<f32> {
        self.springs.row_y.target =
            set_layout.row_top + (self.set_row_idx as f32) * set_layout.row_pitch;
        let set_row_len = self.active_settings_rows().len();
        let is_scrollable = set_row_len > set_layout.visible_rows;
        let scroll_vel_eff = self
            .springs
            .set_scroll_y
            .vel
            .abs()
            .max(self.set_scroll_inertia_vy.abs());
        let scroll_activity = if set_dragging {
            1.0
        } else {
            (scroll_vel_eff / 260.0).min(1.0)
        };
        self.springs.scroll_vis.target = if is_scrollable && self.set_zone != SettingsZone::Adjust {
            if self.set_zone == SettingsZone::Rail {
                0.30 + 0.56 * scroll_activity
            } else {
                0.48 + 0.44 * scroll_activity
            }
        } else {
            0.0
        };
        self.springs.rail_act.target = if self.set_zone == SettingsZone::Rail {
            1.0
        } else {
            0.0
        };
        self.springs.subpage_w.target = if self.is_settings_subpage() { 1.0 } else { 0.0 };
        self.springs.adjust_w.target = if self.set_zone == SettingsZone::Adjust {
            1.0
        } else {
            0.0
        };

        let active_slider = self.active_slider_norm();
        self.springs.takeover_w.target = if active_slider.is_some() { 1.0 } else { 0.0 };
        if let Some(norm) = active_slider {
            self.springs.slider_norm.target = norm;
        } else if let Some(norm) = self.focused_slider_norm()
            && self.springs.takeover_w.v < 0.04
        {
            self.springs.slider_norm.snap(norm);
        }
        active_slider
    }

    pub(super) fn step_audio_and_rms(&mut self, dt: f32, t_sec: f32) -> f32 {
        // USB Lossless track playback progress tick
        let is_usb = self.audio.source == AudioSource::Usb;
        if is_usb
            && self.audio.usb_playing
            && !self.vol.music_muted
            && self.sleep.is_awake()
            && !self.usb_tracks.is_empty()
        {
            let dur = self.usb_tracks[self.audio.usb_idx].dur_s;
            let pos = self.usb_tracks[self.audio.usb_idx].pos_s + dt;
            if pos >= dur {
                self.usb_tracks[self.audio.usb_idx].pos_s = 0.0;
                self.audio.usb_idx = (self.audio.usb_idx + 1) % self.usb_tracks.len();
                self.push_action(KodoAction::UsbSelectTrack(self.audio.usb_idx));
            } else {
                self.usb_tracks[self.audio.usb_idx].pos_s = pos;
            }
        }

        let trk = self.usb_tracks.get(self.audio.usb_idx).copied();
        let st = station_for_freq(self.audio.tuned_freq);
        self.springs.usb_w.target = if is_usb { 1.0 } else { 0.0 };
        self.springs.fm_needle_x.target = if is_usb {
            let frac = trk
                .map(|t| (t.pos_s / t.dur_s.max(1.0)).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            36.0 + frac * 728.0
        } else {
            freq_to_x(self.audio.tuned_freq)
        };
        self.springs.fm_preset_x.target = preset_center_x(self.audio.preset_idx);
        self.springs.fm_fine_w.target = if !is_usb && self.audio.fm_mode == FmMode::FineTune {
            1.0
        } else {
            0.0
        };
        self.springs.fm_energy.target = if is_usb {
            if trk.is_none() {
                0.14
            } else if self.audio.usb_playing {
                trk.map(|t| t.energy).unwrap_or(0.25)
            } else {
                0.25
            }
        } else {
            st.energy
        };

        // Smoothed musical low-pass RMS envelope (TLV320AIC310x external feed or synthetic fallback)
        let eff_music_vol = if self.vol.music_muted {
            0
        } else {
            self.vol.music
        };
        let audio_running = !is_usb || (self.audio.usb_playing && trk.is_some());
        if self.audio_breath_enabled() && eff_music_vol > 0 && audio_running {
            if let Some(ext) = self.audio.external_audio_rms {
                ext
            } else {
                let tempo = if is_usb {
                    trk.map(|t| t.tempo).unwrap_or(1.2)
                } else {
                    st.tempo
                };
                let phrase = 0.5 + 0.5 * (t_sec * tempo * 0.7 + (t_sec * 0.45).sin() * 1.4).sin();
                let pulse = (0.5 + 0.5 * (t_sec * tempo * 2.1).sin()).powi(2);
                (0.35 * phrase + 0.65 * pulse) * ((eff_music_vol as f32) / 24.0).min(1.0)
            }
        } else {
            0.0
        }
    }

    pub(super) fn update_focus_and_palette_targets(
        &mut self,
        base_screen: Screen,
        set_layout: SettingsListLayout,
        active_slider: Option<f32>,
    ) {
        let is_usb = self.audio.source == AudioSource::Usb;
        let cur_row_screen_y = (self.springs.row_y.v - self.springs.set_scroll_y.v)
            .clamp((set_layout.row_top - 34.0).max(80.0), 440.0);
        match base_screen {
            Screen::CarPlay | Screen::Reverse => {}
            Screen::Home => {
                self.springs.focus_x.target = 400.0;
                self.springs.focus_y.target = 236.0;
            }
            Screen::Maps => {
                self.springs.focus_x.target = 400.0;
                self.springs.focus_y.target = if self.map.pack_loaded { 326.0 } else { 266.0 };
            }
            Screen::Vehicle => {
                self.springs.focus_x.target = if self.vehicle_app.zone == VehicleZone::Tabs {
                    self.springs.vehicle_tab_x.target
                } else {
                    400.0
                };
                self.springs.focus_y.target = if self.vehicle_app.zone == VehicleZone::Tabs {
                    crate::layout::VEHICLE_TAB_BEAM_Y
                } else {
                    266.0
                };
            }
            Screen::CarPlayStandby => {
                self.springs.focus_x.target = 400.0;
                self.springs.focus_y.target = match self.bt.standby_mode {
                    StandbyMode::Pairing | StandbyMode::Fault => 266.0,
                    StandbyMode::DeviceList => self.springs.standby_row_y.target,
                };
            }
            Screen::Settings => {
                if active_slider.is_some() {
                    self.springs.focus_x.target =
                        crate::layout::slider_expand_norm_to_x(self.springs.slider_norm.target);
                    self.springs.focus_y.target = cur_row_screen_y;
                } else {
                    self.springs.focus_x.target = if self.set_zone == SettingsZone::Rail {
                        self.springs.cat_x.target
                    } else {
                        400.0
                    };
                    self.springs.focus_y.target = if self.set_zone == SettingsZone::Rail {
                        102.0
                    } else {
                        cur_row_screen_y
                    };
                }
            }
            Screen::Fm => {
                let on_wave = is_usb || self.audio.fm_mode == FmMode::FineTune;
                self.springs.focus_x.target = if on_wave {
                    self.springs.fm_needle_x.target
                } else {
                    self.springs.fm_preset_x.target
                };
                self.springs.focus_y.target = if on_wave { 266.0 } else { 396.0 };
            }
        }

        // Atmospheric two-stop target palette
        let cols = self.target_colors();
        self.springs.c_ar.target = cols.col_a[0];
        self.springs.c_ag.target = cols.col_a[1];
        self.springs.c_ab.target = cols.col_a[2];
        self.springs.c_br.target = cols.col_b[0];
        self.springs.c_bg.target = cols.col_b[1];
        self.springs.c_bb.target = cols.col_b[2];
    }
}
