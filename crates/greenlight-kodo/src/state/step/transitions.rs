//! Reverse, Boot Veil, CarPlay rack-focus, and overlay/horizon spring transition stepping.

use super::super::{
    CARPLAY_ENTER_DISSOLVE_END, HOME_STOP_CARPLAY, KodoAction, KodoEngine, PairingDismissHold,
    REVERSE_EXIT_CARPLAY_UNBLUR_SECS, REVERSE_EXIT_HOLD_TIMEOUT_SECS,
    REVERSE_EXIT_NATIVE_DISSOLVE_SECS, ReverseExitPhase, STANDBY_RECONNECT_HINT_SECS,
    STANDBY_ROW_PITCH, STANDBY_ROW_TOP, Screen,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct CarPlayStepTimeline {
    pub unified_cp_entry: bool,
    pub unified_cp_p: f32,
    pub keep_outgoing: Option<Screen>,
    pub active_cp_exit: Option<f32>,
}

impl KodoEngine {
    pub(super) fn step_bt_and_notice_timers(&mut self, dt: f32) {
        // Track standby reconnect wait time (`"Connecting…"` -> `"Waiting for iPhone"` after ~15 s)
        if !self.carplay_live && !self.paired_devices.is_empty() && self.bt.carplay_fault.is_none()
        {
            self.bt.standby_wait_elapsed_s = (self.bt.standby_wait_elapsed_s + dt).min(60.0);
        } else {
            self.bt.standby_wait_elapsed_s = 0.0;
        }

        // Local 120 s timed BT discoverability countdown (daemon enforces authoritative expiry too!)
        if self.bt.pairing.tick(dt) {
            self.push_action(KodoAction::CancelBtPairing { expired: true });
        }

        // Auto-expire calm BT -> Wi-Fi CarPlay handoff hold cleanly to "Paired"
        if let Some(ref mut hold) = self.bt.connecting_hold {
            hold.remaining_s = (hold.remaining_s - dt).max(0.0);
            if hold.remaining_s <= 0.0 {
                self.bt.connecting_hold = None;
                self.bt.just_paired_hint = false;
                for d in &mut self.paired_devices {
                    d.connecting = false;
                }
                self.bt.standby_wait_elapsed_s = STANDBY_RECONNECT_HINT_SECS;
                self.rebuild_carplay_settings_rows();
            }
        }

        // Auto-expire calm status notice
        if self.status_notice_timer > 0.0 {
            self.status_notice_timer = (self.status_notice_timer - dt).max(0.0);
            if self.status_notice_timer == 0.0 {
                self.status_notice.clear();
            }
        }
        self.step_dev_timers(dt);
    }

    /// Clean-slate 60.0 FPS single-pass Reverse entry & exit choreography:
    /// 1. Reverse Entry: stay crisp during `<= 1.5 s` ADV7182 warmup; on lock run 200 ms crossfade.
    /// 2. Reverse Exit: single seamless 240 ms cross-dissolve directly into CarPlay or native screen
    ///    (holding a calm 1.00x snapshot only if CarPlay video needs a fresh IDR).
    pub(super) fn step_reverse_transitions(&mut self, dt: f32) {
        if self.screen == Screen::Reverse {
            self.reverse.exit_phase = ReverseExitPhase::Idle;
            self.reverse.exit_elapsed_s = 0.0;
            self.reverse.camera.step(true, dt);
            return;
        }

        self.reverse.camera.step(false, dt);
        match self.reverse.exit_phase {
            ReverseExitPhase::Idle => {
                self.springs.rev_w.snap(0.0);
            }
            ReverseExitPhase::HoldingCarPlay => {
                self.reverse.exit_elapsed_s =
                    (self.reverse.exit_elapsed_s + dt).min(REVERSE_EXIT_HOLD_TIMEOUT_SECS + 1.0);
                if self.screen != Screen::CarPlay {
                    self.reverse.exit_phase = ReverseExitPhase::DissolvingToNative;
                    self.reverse.exit_elapsed_s = 0.0;
                    self.springs.rev_w.snap(0.0);
                } else if self.cp_launch.video_ready {
                    self.reverse.exit_phase = ReverseExitPhase::UnblurringCarPlay;
                    self.reverse.exit_elapsed_s = 0.0;
                    self.springs.rev_w.snap(0.0);
                } else if !self.carplay_live
                    || self.reverse.exit_elapsed_s >= REVERSE_EXIT_HOLD_TIMEOUT_SECS
                {
                    if self.carplay_live {
                        self.push_action(KodoAction::ReturnFromCarPlay);
                    }
                    self.screen = Screen::Home;
                    self.sync_nav_stack_for_screen(Screen::Home);
                    self.home_idx = HOME_STOP_CARPLAY;
                    self.snap_native_plane_weights(Screen::Home);
                    self.reverse.exit_phase = ReverseExitPhase::DissolvingToNative;
                    self.reverse.exit_elapsed_s = 0.0;
                    self.springs.rev_w.snap(0.0);
                } else {
                    self.springs.rev_w.snap(1.0);
                }
            }
            ReverseExitPhase::UnblurringCarPlay => {
                self.springs.rev_w.snap(0.0);
                if self.screen != Screen::CarPlay {
                    self.reverse.exit_phase = ReverseExitPhase::Idle;
                    self.reverse.exit_elapsed_s = 0.0;
                } else {
                    self.reverse.exit_elapsed_s =
                        (self.reverse.exit_elapsed_s + dt).min(REVERSE_EXIT_CARPLAY_UNBLUR_SECS);
                    if self.reverse.exit_elapsed_s >= REVERSE_EXIT_CARPLAY_UNBLUR_SECS {
                        self.reverse.exit_phase = ReverseExitPhase::Idle;
                        self.reverse.exit_elapsed_s = 0.0;
                        self.cp_launch.transition.settle_carplay();
                        self.springs.cp_w.snap(1.0);
                    }
                }
            }
            ReverseExitPhase::DissolvingToNative => {
                self.springs.rev_w.snap(0.0);
                self.reverse.exit_elapsed_s =
                    (self.reverse.exit_elapsed_s + dt).min(REVERSE_EXIT_NATIVE_DISSOLVE_SECS);
                if self.reverse.exit_elapsed_s >= REVERSE_EXIT_NATIVE_DISSOLVE_SECS {
                    self.reverse.exit_phase = ReverseExitPhase::Idle;
                    self.reverse.exit_elapsed_s = 0.0;
                }
            }
        }
    }

    pub(super) fn step_boot_veil_and_carplay_transitions(
        &mut self,
        dt: f32,
    ) -> CarPlayStepTimeline {
        // Sculpted Low-Profile Mazda Crest Boot Veil timeline: 8.0 s phone-absent fallback,
        // bounded 13.0 s grace while a paired phone is actively mid-handoff over BT -> Wi-Fi.
        let active_handoff = self.has_active_carplay_handoff();
        if self.boot_veil.step(
            dt,
            self.sleep.is_awake() && self.screen != Screen::Reverse,
            !self.cp_launch.pending_foreground && self.screen == Screen::Home,
            active_handoff,
        ) {
            self.cp_launch.transition.clear_boot_veil_flag();
            self.sleep.snap_settled_awake();
            self.springs.wake.snap(1.0);
        }

        // Unified Greenlight -> CarPlay rack-focus entry (`320 ms easeOutCubic`, exact 1:1 mirror of exit).
        if self.screen == Screen::CarPlay && self.reverse.exit_phase == ReverseExitPhase::Idle {
            if let Some(timeout_dest) = self.cp_launch.transition.step_entry(
                dt,
                self.boot_veil.is_exiting_to_carplay(),
                self.cp_launch.video_ready,
            ) {
                self.go_screen(timeout_dest);
            }
        } else if self.screen != Screen::Reverse {
            self.cp_launch.transition.clear_entry_only();
        }

        // Symmetric `320 ms easeOutCubic` CarPlay -> Greenlight exit timeline.
        let can_run_cp_exit = self.screen != Screen::CarPlay
            && self.screen != Screen::Reverse
            && self.reverse.exit_phase == ReverseExitPhase::Idle;
        let active_cp_exit = self.cp_launch.transition.step_exit(dt, can_run_cp_exit);

        let unified_cp_entry = self.screen == Screen::CarPlay
            && self.reverse.exit_phase == ReverseExitPhase::Idle
            && self.cp_launch.transition.enter_from().is_some();
        let unified_cp_p = if unified_cp_entry {
            self.cp_launch
                .transition
                .unblur_progress(self.cp_launch.video_ready)
        } else {
            0.0
        };
        let keep_outgoing = self.carplay_keep_outgoing();

        CarPlayStepTimeline {
            unified_cp_entry,
            unified_cp_p,
            keep_outgoing,
            active_cp_exit,
        }
    }

    pub(in crate::state) fn carplay_keep_outgoing(&self) -> Option<Screen> {
        let unified_cp_entry = self.screen == Screen::CarPlay
            && self.reverse.exit_phase == ReverseExitPhase::Idle
            && self.cp_launch.transition.enter_from().is_some();
        if !unified_cp_entry || self.cp_launch.transition.from_boot_veil() {
            return None;
        }
        let unified_cp_p = self
            .cp_launch
            .transition
            .unblur_progress(self.cp_launch.video_ready);
        if unified_cp_p < CARPLAY_ENTER_DISSOLVE_END {
            self.cp_launch.transition.enter_from()
        } else {
            None
        }
    }

    pub(super) fn update_plane_weight_targets(
        &mut self,
        base_screen: Screen,
        keep_outgoing: Option<Screen>,
    ) {
        self.springs.home_w.target =
            if base_screen == Screen::Home || keep_outgoing == Some(Screen::Home) {
                1.0
            } else {
                0.0
            };
        self.springs.set_w.target =
            if base_screen == Screen::Settings || keep_outgoing == Some(Screen::Settings) {
                1.0
            } else {
                0.0
            };
        self.springs.fm_w.target = if base_screen == Screen::Fm || keep_outgoing == Some(Screen::Fm)
        {
            1.0
        } else {
            0.0
        };
        self.springs.maps_w.target =
            if base_screen == Screen::Maps || keep_outgoing == Some(Screen::Maps) {
                1.0
            } else {
                0.0
            };
        self.springs.vehicle_w.target =
            if base_screen == Screen::Vehicle || keep_outgoing == Some(Screen::Vehicle) {
                1.0
            } else {
                0.0
            };
        self.springs.map_recenter_w.target =
            if base_screen == Screen::Maps && self.map.pack_loaded && self.map.panned {
                1.0
            } else {
                0.0
            };
        self.springs.standby_w.target = if base_screen == Screen::CarPlayStandby
            || keep_outgoing == Some(Screen::CarPlayStandby)
        {
            1.0
        } else {
            0.0
        };
    }

    pub(super) fn update_overlay_and_horizon_targets(
        &mut self,
        dt: f32,
        base_screen: Screen,
        is_rev: bool,
    ) {
        self.springs.standby_row_y.target =
            STANDBY_ROW_TOP + (self.bt.standby_row_idx as f32) * STANDBY_ROW_PITCH;
        self.springs.cp_w.target = if base_screen == Screen::CarPlay {
            1.0
        } else {
            0.0
        };
        self.springs.day_w.target = if self.effective_day_mode() { 1.0 } else { 0.0 };
        self.springs.steer.target = if self.reverse.has_live_steering {
            self.reverse.steer_deg
        } else {
            0.0
        };

        // Spatial Device Horizon, In-Place Pairing, Settings inline expansion & Confirmation springs
        // (strictly 0.0 during FMVSS 111 Reverse; preserve 1:1 finger-tracked `dive_s` while dragging!)
        if (is_rev || base_screen != Screen::Home) && self.home_drag.is_vertical_dive() {
            self.home_drag.clear();
        }
        if is_rev {
            self.clear_pairing_dismiss_immediate();
        }
        let hold_dive = self.bt.pairing_dismiss.holds_dive();
        let hold_morph = self.bt.pairing_dismiss.holds_pairing_morph();
        if !self.home_drag.is_vertical_dive() {
            self.springs.dive_s.target = if !is_rev
                && ((base_screen == Screen::Home && self.horizon.is_device_horizon_open())
                    || hold_dive)
            {
                1.0
            } else {
                0.0
            };
        }
        self.springs.dev_pos_s.target = self.dev_idx.min(self.paired_devices.len()) as f32;
        self.springs.pairing_morph_s.target = if !is_rev
            && ((base_screen == Screen::Home && self.horizon.is_pairing_open()) || hold_morph)
        {
            1.0
        } else {
            0.0
        };
        self.springs.phone_expand_s.target =
            if !is_rev && base_screen == Screen::Settings && self.bt.expanded_phone_idx.is_some() {
                1.0
            } else {
                0.0
            };
        self.springs.phone_inline_action_s.target = (self.bt.phone_inline_action.min(1)) as f32;
        // Alert open/dismiss spring: calm inhale (k=210, d=28), snappier exhale (k=260, d=31).
        // After an explicit action selection, hold confirm_w briefly (85 ms) while confirm_focus_y
        // actively springs toward the chosen row and pulls it toward vertical center.
        let confirm_holding = !is_rev && self.modals.tick_dismiss_hold(dt);
        if !is_rev && (self.modals.is_open() || confirm_holding) {
            self.springs.confirm_w.k = 210.0;
            self.springs.confirm_w.d = 28.0;
            self.springs.confirm_w.target = 1.0;
        } else {
            self.springs.confirm_w.k = 260.0;
            self.springs.confirm_w.d = 31.0;
            self.springs.confirm_w.target = 0.0;
        }
        if let Some(kind) = self.modals.active() {
            let focus_idx = self.modals.focus_idx();
            self.springs.confirm_focus_y.target =
                crate::layout::confirm_action_y(kind.action_count(), focus_idx);
            self.springs.confirm_danger.target = kind.beam_danger_target(focus_idx);
        }

        // Safety Rule (FMVSS 111): Reverse suppresses all modals/inline actions at 0 ms; `rev_w` is driven
        // cleanly by Reverse entry/exit state (0.0 during crisp WarmingUpPassthrough, 1.0 when locked/blurring).
        if is_rev {
            self.springs.phone_expand_s.snap(0.0);
            self.springs.confirm_w.snap(0.0);
            self.springs.confirm_danger.snap(0.0);
            self.modals.clear_visual();
            let rev_active_visual = self.reverse.cold_boot
                || self.reverse.had_lock_this_session
                || self.reverse.camera.is_live()
                || !self.reverse.camera.is_warmup_active(true);
            self.springs
                .rev_w
                .snap(if rev_active_visual { 1.0 } else { 0.0 });
        }
    }

    pub(super) fn finalize_step_transitions(
        &mut self,
        dt: f32,
        base_screen: Screen,
        is_rev: bool,
        cp_timeline: CarPlayStepTimeline,
    ) {
        // Cohesive 520 ms 4-stage First Breath reveal vs deterministic 220 ms ACC-OFF Horizon Exhale.
        if let Some(snapped_wake) = self.sleep.step_wake_curve(dt) {
            self.springs.wake.snap(snapped_wake);
        }

        // Guarantee 0ms Reverse modal/inline suppression & 1:1 Home finger-drag backdrops stay exact
        if is_rev {
            self.clear_pairing_dismiss_immediate();
            self.springs.phone_expand_s.snap(0.0);
            self.springs.confirm_w.snap(0.0);
            self.springs.confirm_danger.snap(0.0);
            self.modals.clear_visual();
        } else if !self.modals.is_open()
            && !self.modals.is_dismiss_holding()
            && self.springs.confirm_w.v <= 0.005
            && self.springs.confirm_w.vel.abs() < 0.05
        {
            self.springs.confirm_w.snap(0.0);
            self.springs.confirm_danger.snap(0.0);
            self.modals.clear_visual();
        }
        if self.home_drag.is_horizontal() && base_screen == Screen::Home && !is_rev {
            self.sync_home_drag_backdrops();
        }

        // Lock unified `Greenlight -> CarPlay` weights cleanly onto the single `unified_cp_p` timeline.
        if cp_timeline.unified_cp_entry {
            self.springs.cp_w.snap(cp_timeline.unified_cp_p);
            self.springs.home_w.snap(0.0);
            self.springs.set_w.snap(0.0);
            self.springs.fm_w.snap(0.0);
            self.springs.maps_w.snap(0.0);
            self.springs.vehicle_w.snap(0.0);
            self.springs.standby_w.snap(0.0);
            match cp_timeline.keep_outgoing {
                Some(Screen::Home) => self.springs.home_w.snap(1.0),
                Some(Screen::Settings) => self.springs.set_w.snap(1.0),
                Some(Screen::Fm) => self.springs.fm_w.snap(1.0),
                Some(Screen::Maps) => self.springs.maps_w.snap(1.0),
                Some(Screen::Vehicle) => self.springs.vehicle_w.snap(1.0),
                Some(Screen::CarPlayStandby) => self.springs.standby_w.snap(1.0),
                Some(Screen::CarPlay | Screen::Reverse) | None => {}
            }
            self.cp_launch
                .transition
                .finish_entry_if_done(self.cp_launch.video_ready);
        } else if let Some(exit_p) = cp_timeline.active_cp_exit {
            let cp_w_now = (1.0 - exit_p).clamp(0.0, 1.0);
            self.springs.cp_w.snap(cp_w_now);
            if self.cp_launch.transition.finish_exit_if_done() {
                self.springs.cp_w.snap(0.0);
            }
        } else if self.screen == Screen::CarPlay
            && self.reverse.exit_phase == ReverseExitPhase::Idle
        {
            self.cp_launch
                .transition
                .finish_entry_if_done(self.cp_launch.video_ready);
        }
        if !is_rev {
            self.step_pairing_dismiss_settle(base_screen);
        }
    }

    fn step_pairing_dismiss_settle(&mut self, base_screen: Screen) {
        match self.bt.pairing_dismiss {
            PairingDismissHold::None => {}
            PairingDismissHold::ToHome { .. } => {
                if base_screen != Screen::Home || self.springs.dive_s.v <= 0.01 {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.pairing_morph_s.snap(0.0);
                }
            }
            PairingDismissHold::ToDeviceHorizon { .. } => {
                if base_screen != Screen::Home
                    || self.springs.pairing_morph_s.v <= 0.01
                    || self.springs.dive_s.v <= 0.01
                {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.pairing_morph_s.snap(0.0);
                }
            }
            PairingDismissHold::CrossScreen { .. } => {
                if base_screen == Screen::Home || self.springs.home_w.v <= 0.01 {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.dive_s.snap(0.0);
                    self.springs.pairing_morph_s.snap(0.0);
                }
            }
            PairingDismissHold::FromStandby { .. } => {
                if base_screen == Screen::CarPlayStandby || self.springs.standby_w.v <= 0.01 {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                }
            }
        }
    }
}
