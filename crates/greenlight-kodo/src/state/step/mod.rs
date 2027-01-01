//! 60 Hz zero-alloc Kodo spring physics integration and transition pipeline.

mod transitions;
mod vehicle_and_audio;
mod volume_hud;

use super::touch::DragMode;
use super::{
    KodoAction, KodoEngine, KodoFrameState, Screen, compute_3d_poses_with_settings_sub,
    settings_cat_x,
};

impl KodoEngine {
    /// Advances all critically-damped springs, 3D projective poses, 48-point focal glyph morph,
    /// audio breath, USB progress, BT 120 s countdown, and timers by `dt_s` with strictly zero heap allocations.
    pub fn step(&mut self, dt_s: f32, now_s: f64) -> &KodoFrameState {
        // Anchor every step across the cold-boot First Breath reveal (`wake < 0.995`) to
        // <= 16.67 ms so early boot scheduling jitter never teleports or skips reveal frames;
        // clear the clamp immediately once `wake` settles (`>= 0.995`).
        let max_dt = self.sleep.step_max_dt(self.springs.wake.v);
        let dt = if dt_s.is_finite() {
            dt_s.clamp(0.0, max_dt)
        } else {
            0.0
        };
        let t_sec = now_s as f32;
        self.frame.time_s = t_sec;

        self.step_bt_and_notice_timers(dt);
        self.step_reverse_transitions(dt);
        let cp_timeline = self.step_boot_veil_and_carplay_transitions(dt);

        self.springs.wake.target = self.sleep.wake_target();
        if !self.home_drag.is_horizontal() {
            let target_stop = self.home_idx as f32;
            self.springs.home_scroll.target = target_stop;
            self.springs.dot_lead.target = target_stop;
            self.springs.dot_trail.target = target_stop;
        }

        let is_rev = self.screen == Screen::Reverse;
        let base_screen = if is_rev {
            self.prev_screen
        } else {
            self.screen
        };
        let set_layout = self.settings_list_layout();
        let set_dragging = self.drag.is_some_and(|d| d.mode == DragMode::SetScroll);

        self.update_plane_weight_targets(base_screen, cp_timeline.keep_outgoing);
        self.step_maps_and_settings_inertia(dt, set_layout, set_dragging);
        self.update_overlay_and_horizon_targets(dt, base_screen, is_rev);

        // Continuous live Home backdrop weights driven by home_scroll.v
        self.update_home_backdrop_targets(base_screen, is_rev);

        // CarPlay-Primary 3-Level Z-Depth Hierarchy: 0 = CarPlay, 1 = Home, 2 = FM/USB, Maps, Vehicle, Settings, or Standby
        self.springs.cam_z.target = match base_screen {
            Screen::CarPlay => 0.0,
            Screen::Home => 1.0,
            Screen::Fm
            | Screen::Maps
            | Screen::Vehicle
            | Screen::Settings
            | Screen::CarPlayStandby
            | Screen::Reverse => 2.0,
        };
        self.springs.cat_x.target = settings_cat_x(self.set_cat_idx, self.settings.len());
        self.ensure_valid_vehicle_tab(false);

        self.step_vehicle_kinematics(dt);
        let active_slider = self.update_settings_spring_targets(set_layout, set_dragging);
        let audio_rms = self.step_audio_and_rms(dt, t_sec);

        // CarPlay wireless arrival shimmer sweep & active phone call elapsed timer
        if self.cp_wave < 1.5 {
            self.cp_wave += dt * 1.15;
        }
        if let Some(elapsed) = self.vol.call_elapsed_s.as_mut() {
            *elapsed += dt;
        }

        self.step_volume_hud(dt);
        self.update_focus_and_palette_targets(base_screen, set_layout, active_slider);

        // Integrate all springs
        self.springs.step_all(
            dt,
            self.home_drag.is_horizontal(),
            self.home_drag.is_vertical_dive(),
        );

        self.finalize_step_transitions(dt, base_screen, is_rev, cp_timeline);
        self.step_settings_sub_transition(dt, is_rev);
        self.step_vehicle_3d_rig(dt, t_sec, base_screen, cp_timeline.keep_outgoing, is_rev);
        let raw_curtain = self.screen_curtain.step(dt);

        // Compute 3D projective poses (subtle -3% Z-recede on ACC-OFF exhale and manual Screen Off;
        // symmetric -130 px / +0.14 rad horizon glide on BOTH `Greenlight -> CarPlay` entry AND
        // `CarPlay -> Greenlight` exit, plus in-Settings Horizon Depth Step Push/Pop).
        let curtain_recede = if is_rev { 0.0 } else { raw_curtain };
        let exhale_recede = self
            .sleep
            .exhale_recede(self.springs.wake.v)
            .max(curtain_recede);
        let poses = compute_3d_poses_with_settings_sub(
            &self.springs,
            exhale_recede,
            if cp_timeline.unified_cp_entry {
                self.cp_launch.transition.enter_from()
            } else {
                None
            },
            cp_timeline.unified_cp_p,
            self.cp_launch.transition.exit_to(),
            self.set_sub,
        );
        self.springs.cam_roll.target = poses.cam_target_roll;
        self.springs.cam_yaw.target = poses.cam_target_yaw;
        self.springs.cam_pitch.target = poses.cam_target_pitch;
        self.ripple_energy = (self.ripple_energy - dt * 2.8).max(0.0);

        // Emit RequestDeepSleep once ACC-Off sleep exhale completes (NEVER during hardware Reverse!)
        if self
            .sleep
            .take_deep_sleep_request(self.reverse.hw_engaged, self.springs.wake.v)
        {
            self.push_action(KodoAction::RequestDeepSleep);
        }

        self.sync_frame_from_state(poses, audio_rms);
        &self.frame
    }
}
