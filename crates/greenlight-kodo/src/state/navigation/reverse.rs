//! FMVSS 111 Reverse preemption, cold-Reverse boot, camera signal tracking, and Reverse exit.

use super::super::{
    CarPlayReturnTarget, HOME_STOP_CARPLAY, KodoEngine, REVERSE_ENTRY_TRANSITION_SECS,
    ReverseCameraTracker, ReverseExitPhase, Screen,
};

impl KodoEngine {
    pub(crate) fn handle_reverse_changed(&mut self, engaged: bool) {
        if engaged {
            self.enter_reverse(true);
        } else {
            self.reverse.hw_engaged = false;
            if self.screen == Screen::Reverse {
                // If CarPlay connected while in Reverse (cold-boot Reverse or Boot Veil Reverse)
                // and the driver had not disarmed boot auto-launch on Home Stop 0, jump directly
                // from Reverse -> CarPlay without dumping to Home.
                let jump_to_carplay = self.carplay_live
                    && !self.sleep.pending_sleep_after_reverse()
                    && self.prev_screen == Screen::Home
                    && self.home_idx == HOME_STOP_CARPLAY
                    && !self.horizon.is_device_horizon_open()
                    && !self.bt.pairing.is_active()
                    && self.cp_launch.boot_auto_launch_armed
                    && !self.modals.is_open()
                    && !self.is_lifecycle_op_blocking_input();
                let target = if jump_to_carplay {
                    self.cp_launch.boot_auto_launch_armed = false;
                    self.cancel_boot_veil_immediate();
                    Screen::CarPlay
                } else {
                    self.prev_screen
                };
                self.exit_reverse_to(target);
            }
            if self.sleep.take_pending_sleep_after_reverse() {
                self.set_awake(false);
            } else {
                self.sync_critical_warning_modal();
                self.maybe_present_usb_os_bundle_prompt();
            }
        }
    }

    /// Cold-boot or watchdog respawn directly into hardware Reverse (FMVSS 111):
    /// pre-seeds the live/warming camera state and sets `cold_reverse_boot = true` so the
    /// renderer skips Home/mist/Kawase crossfade compilation and presents Frame 1 on the
    /// single-pass Reverse shader in `< 20 ms`. Cleared cleanly on Reverse exit.
    pub fn enter_cold_reverse_boot(&mut self, camera_locked: bool, camera_warming_up: bool) {
        self.boot_veil.cancel_immediate();
        self.reverse.cold_boot = true;
        self.set_reverse_camera_signal(camera_locked, camera_warming_up);
        self.enter_reverse(true);
        self.sync_frame_immediate();
    }

    pub(crate) fn set_reverse_camera_signal(&mut self, locked: bool, warming_up: bool) {
        let prev_live = self.reverse.camera.is_live();
        if locked {
            if !prev_live {
                let fade = if self.reverse.cold_boot {
                    REVERSE_ENTRY_TRANSITION_SECS
                } else {
                    0.0
                };
                self.reverse.camera = ReverseCameraTracker::Locked {
                    fade_elapsed_s: fade,
                };
            }
            if self.screen == Screen::Reverse {
                self.reverse.had_lock_this_session = true;
                self.springs.rev_w.snap(1.0);
            }
        } else {
            if warming_up {
                // Only reset warm-up grace on fresh transition out of lock or Lost (never reset on
                // repeated 60 Hz warm-up polls so the 1.5 s fail-safe always fires!).
                if prev_live || !self.reverse.camera.is_warming_up_raw() {
                    self.reverse.camera = ReverseCameraTracker::WarmingUp { elapsed_s: 0.0 };
                }
            } else {
                self.reverse.camera = ReverseCameraTracker::Lost;
            }
            if self.screen == Screen::Reverse
                && (!warming_up || self.reverse.cold_boot || self.reverse.had_lock_this_session)
            {
                self.springs.rev_w.snap(1.0);
            }
        }
    }

    pub(crate) fn enter_reverse(&mut self, hardware: bool) {
        let from_cold_boot = self.sleep.is_cold_boot_reveal_armed();
        self.boot_veil.on_enter_reverse();
        if from_cold_boot {
            self.reverse.cold_boot = true;
        }
        if hardware {
            self.reverse.hw_engaged = true;
        }
        if !self.sleep.is_awake() {
            self.set_awake(true);
        }
        // FMVSS 111: dismiss any non-SSP confirmation overlay, Pairing exit latch,
        // active Developer QR Wi-Fi setup session, & inline phone expansion at 0 ms!
        self.collapse_expanded_phone(true);
        self.clear_pairing_dismiss_immediate();
        self.abort_dev_wifi_qr_if_active(None);
        self.settle_settings_sub_transition();
        self.stop_dev_live_ssh_if_active();
        self.modals.dismiss_on_reverse();
        if self.screen != Screen::Reverse {
            self.prev_screen = self.screen;
            self.reverse.had_lock_this_session = self.reverse.camera.is_live();
            self.reverse.camera.reset_timers();
            if self.reverse.cold_boot {
                self.reverse.camera.snap_fade_complete();
            }
        } else if self.reverse.cold_boot && self.reverse.camera.is_live() {
            self.reverse.had_lock_this_session = true;
            self.reverse.camera.snap_fade_complete();
        }
        self.cp_launch.transition.clear_boot_veil_flag();
        self.cp_launch.transition.clear_exit();
        self.reverse.exit_phase = ReverseExitPhase::Idle;
        self.reverse.exit_elapsed_s = 0.0;
        self.screen = Screen::Reverse;
        self.drag = None;
        self.home_drag.clear();
        self.set_scroll_inertia_vy = 0.0;
        self.clear_map_drag_inertia();
        // FMVSS 111: 0 ms instant wake + modal/inline clear (keep outgoing view crisp while warming up!)
        self.sleep.snap_settled_awake();
        self.springs.wake.snap(1.0);
        self.springs.phone_expand_s.snap(0.0);
        self.springs.confirm_w.snap(0.0);
        self.vehicle_3d.snap_for_reverse();
        let rev_active_visual = self.reverse.cold_boot
            || self.reverse.had_lock_this_session
            || self.reverse.camera.is_live()
            || !self.reverse.camera.is_warming_up_raw();
        self.springs
            .rev_w
            .snap(if rev_active_visual { 1.0 } else { 0.0 });
    }

    pub(crate) fn exit_reverse_to(&mut self, target: Screen) {
        let had_live_camera = self.reverse.camera.is_live();
        let was_cold_reverse = self.reverse.cold_boot;
        let prev_before_rev = self.prev_screen;
        self.reverse.cold_boot = false;
        self.reverse.had_lock_this_session = false;
        // Keep Boot Veil armed ONLY if returning to Home while still armed, paired, and within
        // its effective timeout (8.0 s phone-absent, 13.0 s during active BT -> Wi-Fi handoff).
        let eligible_keep_veil = target == Screen::Home
            && self.cp_launch.boot_auto_launch_armed
            && !self.paired_devices.is_empty()
            && !self.carplay_live
            && !self.modals.is_open()
            && !self.is_lifecycle_op_blocking_input();
        let active_handoff = self.has_active_carplay_handoff();
        if !self
            .boot_veil
            .should_keep_on_reverse_exit(eligible_keep_veil, active_handoff)
        {
            self.cancel_boot_veil_immediate();
        }
        self.reverse.camera.reset_timers();
        self.reverse.exit_elapsed_s = 0.0;
        if target == Screen::CarPlay {
            if !self.carplay_live {
                self.screen = Screen::Home;
                self.sync_nav_stack_for_screen(Screen::Home);
                self.home_idx = HOME_STOP_CARPLAY;
                self.snap_native_plane_weights(Screen::Home);
                if was_cold_reverse {
                    self.snap_mist_state_for_screen(Screen::Home);
                }
                self.reverse.exit_phase = if had_live_camera {
                    ReverseExitPhase::DissolvingToNative
                } else {
                    ReverseExitPhase::Idle
                };
                self.springs.rev_w.snap(0.0);
                self.sync_critical_warning_modal();
                return;
            }
            self.screen = Screen::CarPlay;
            self.sync_nav_stack_for_screen(Screen::CarPlay);
            if prev_before_rev != Screen::CarPlay {
                self.cp_launch.return_target = CarPlayReturnTarget {
                    screen: Screen::Home,
                    home_idx: HOME_STOP_CARPLAY,
                };
                // Zero all native plane weights and snap camera depth/pose to settled CarPlay so
                // Home never peeks behind Reverse -> CarPlay and an invisible `cam_z: 1 -> 0`
                // spring decay never holds settled CarPlay in transition for ~950 ms.
                self.springs.home_w.snap(0.0);
                self.springs.set_w.snap(0.0);
                self.springs.fm_w.snap(0.0);
                self.springs.maps_w.snap(0.0);
                self.springs.vehicle_w.snap(0.0);
                self.springs.standby_w.snap(0.0);
                self.springs.cam_z.snap(0.0);
                self.springs.cam_roll.snap(0.0);
                self.springs.cam_yaw.snap(0.0);
                self.springs.cam_pitch.snap(-0.06);
                self.frame.screen_w = [0.0, 0.0, 0.0];
                self.frame.maps_w = 0.0;
                self.frame.vehicle_w = 0.0;
                self.frame.standby_w = 0.0;
                self.frame.cam_z = 0.0;
                self.frame.cam_vel = 0.0;
            }
            if had_live_camera {
                // Single seamless 240 ms easeOutCubic cross-dissolve: Reverse (1.00x) -> CarPlay (1.00x).
                if self.cp_launch.video_ready {
                    self.reverse.exit_phase = ReverseExitPhase::UnblurringCarPlay;
                    self.cp_launch.transition.settle_carplay();
                    self.springs.cp_w.snap(1.0);
                    self.frame.carplay.w = 1.0;
                    self.springs.rev_w.snap(0.0);
                } else {
                    self.reverse.exit_phase = ReverseExitPhase::HoldingCarPlay;
                    self.cp_launch.transition.clear();
                    self.springs.cp_w.snap(1.0);
                    self.frame.carplay.w = 1.0;
                    self.springs.rev_w.snap(1.0);
                }
            } else {
                // Exited during < 1.5 s warmup or SignalUnavailable:
                // - If already on live crisp CarPlay, return instantaneously with 0 ms flash.
                // - If jumping from cold-Reverse / Home to CarPlay, lift cleanly out of `#000000`
                //   obsidian (with 4.0 s fallback if IDR is still arriving).
                self.reverse.exit_phase = ReverseExitPhase::Idle;
                self.springs.rev_w.snap(0.0);
                if prev_before_rev == Screen::CarPlay && self.cp_launch.video_ready {
                    self.cp_launch.transition.settle_carplay();
                    self.springs.cp_w.snap(1.0);
                    self.frame.carplay.w = 1.0;
                } else {
                    self.cp_launch
                        .transition
                        .begin_enter_from_obsidian(Screen::Home);
                    self.springs.cp_w.snap(0.0);
                    self.frame.carplay.w = 0.0;
                }
            }
        } else {
            self.screen = target;
            if self.nav_stack.top().screen() != target {
                self.sync_nav_stack_for_screen(target);
            }
            self.snap_native_plane_weights(target);
            if was_cold_reverse {
                self.snap_mist_state_for_screen(target);
            }
            if had_live_camera {
                self.reverse.exit_phase = ReverseExitPhase::DissolvingToNative;
                self.springs.rev_w.snap(0.0);
            } else {
                self.reverse.exit_phase = ReverseExitPhase::Idle;
                self.springs.rev_w.snap(0.0);
            }
        }
        self.sync_critical_warning_modal();
    }

    pub(crate) fn snap_native_plane_weights(&mut self, dest: Screen) {
        let hw = if dest == Screen::Home { 1.0 } else { 0.0 };
        let sw = if dest == Screen::Settings { 1.0 } else { 0.0 };
        let fw = if dest == Screen::Fm { 1.0 } else { 0.0 };
        let mw = if dest == Screen::Maps { 1.0 } else { 0.0 };
        let vw = if dest == Screen::Vehicle { 1.0 } else { 0.0 };
        let stw = if dest == Screen::CarPlayStandby {
            1.0
        } else {
            0.0
        };
        self.springs.home_w.snap(hw);
        self.springs.set_w.snap(sw);
        self.springs.fm_w.snap(fw);
        self.springs.maps_w.snap(mw);
        self.springs.vehicle_w.snap(vw);
        self.springs.standby_w.snap(stw);
        self.springs.cp_w.snap(0.0);
        self.frame.screen_w = [hw, sw, fw];
        self.frame.maps_w = mw;
        self.frame.vehicle_w = vw;
        self.frame.standby_w = stw;
        self.frame.carplay.w = 0.0;
    }
}
