//! Screen transitions, wake/sleep exhale, navigation stack sync, and atmospheric mist snap.

mod hydration;
mod reverse;

use super::nav::NavRoute;
use super::{
    AudioSource, BtPairingSession, CarPlayReturnTarget, FmMode, HOME_STOP_CARPLAY, HOME_STOP_MAPS,
    HOME_STOP_VEHICLE, KodoAction, KodoEngine, PairingDismissHold, Screen, SettingRowId,
    SettingsZone, StandbyMode, VehicleTab, VehicleZone, WAKE_REVEAL_D, WAKE_REVEAL_K, WAKE_SLEEP_D,
    WAKE_SLEEP_K,
};

impl KodoEngine {
    /// Cold-boot directly into Door-Open Stealth Pre-Wake (`awake = false`, `wake` snapped to
    /// exact `0.0`) so Frame 0 stays pure `#000000` with 0 shaders / 0 draw calls (never emitting
    /// a bright Frame 0 or a 220 ms `1.0 -> 0.0` exhale) and immediately enters `settled_stealth_dark`
    /// warmup while LVDS is asleep.
    pub fn enter_cold_stealth_sleep(&mut self) {
        self.sleep.enter_cold_stealth_sleep();
        self.home_drag.clear();
        self.cp_launch.pending_foreground = false;
        self.settle_settings_sub_transition();
        self.springs.wake.k = WAKE_SLEEP_K;
        self.springs.wake.d = WAKE_SLEEP_D;
        self.springs.wake.snap(0.0);
        self.sync_frame_immediate();
    }

    pub(crate) fn set_awake(&mut self, awake: bool) {
        if !awake && self.reverse.hw_engaged {
            // FMVSS 111 safety rule: NEVER sleep or emit RequestDeepSleep while hardware Reverse is engaged!
            self.sleep.defer_sleep_until_reverse_exit();
            self.springs.wake.target = 1.0;
            return;
        }
        let was_awake = if awake {
            self.springs.wake.k = WAKE_REVEAL_K;
            self.springs.wake.d = WAKE_REVEAL_D;
            self.sleep.wake_up(self.springs.wake.v)
        } else {
            self.springs.wake.k = WAKE_SLEEP_K;
            self.springs.wake.d = WAKE_SLEEP_D;
            self.sleep.begin_sleep(self.springs.wake.v)
        };
        self.springs.wake.target = if awake { 1.0 } else { 0.0 };
        if awake {
            self.sync_critical_warning_modal();
            self.maybe_present_usb_os_bundle_prompt();
            if !was_awake {
                let blocked_by_reverse = self.reverse.hw_engaged || self.screen == Screen::Reverse;
                let blocked_by_modal = self.modals.is_open()
                    || self.is_lifecycle_op_blocking_input()
                    || self.bt.pairing.is_active();
                if blocked_by_reverse || blocked_by_modal {
                    self.boot_veil.disarm_wake_wait();
                } else if self.carplay_live
                    && self.cp_launch.boot_auto_launch_armed
                    && self.screen == Screen::Home
                    && self.home_idx == HOME_STOP_CARPLAY
                    && !self.horizon.is_device_horizon_open()
                {
                    // Door-Open Stealth Pre-Wake already connected CarPlay in the dark before ACC ON!
                    // Never replay Boot Veil; wake straight into `Screen::CarPlay` from obsidian.
                    self.cp_launch.boot_auto_launch_armed = false;
                    self.boot_veil.cancel_immediate();
                    self.cp_launch.pending_foreground = false;
                    self.stop_pairing_if_active();
                    self.close_device_horizon(false);
                    self.sleep.snap_settled_awake();
                    self.springs.wake.snap(1.0);
                    self.go_screen_from_dark_into_carplay();
                } else if self.boot_veil.is_armed_for_wake() {
                    self.boot_veil.disarm_wake_wait();
                    let _ = self.try_arm_boot_veil();
                }
                // Strict one-shot invariant: once the display has woken/revealed once, Boot Veil
                // may never activate or replay on any subsequent ACC crank dip or wake bounce.
                self.boot_veil.consume();
            }
        } else {
            // Only cancel/consume Boot Veil on a real `Awake -> Dark` transition (preserving
            // `ArmedForWake` across redundant `false -> false` Pre-Wake power ticks while still
            // enforcing strict one-shot crank-dip immunity after real wake!).
            if was_awake {
                self.cancel_boot_veil_immediate();
            }
            self.deny_ssh_auth_if_open();
            self.modals.dismiss_on_sleep();
            self.abort_dev_wifi_qr_if_active(None);
            self.stop_dev_live_ssh_if_active();
            // ACC-off / sleep clears active vehicle warnings and resets the ignition-cycle
            // critical-warning acknowledgment set cleanly.
            self.clear_vehicle_warnings();
            self.cp_launch.pending_foreground = false;
            self.drag = None;
            self.home_drag.clear();
            self.set_scroll_inertia_vy = 0.0;
            self.settle_settings_sub_transition();
            self.clear_map_drag_inertia();
        }
    }

    pub(crate) fn go_screen(&mut self, scr: Screen) {
        self.go_screen_inner(scr, true, false);
    }

    pub(crate) fn go_screen_silent(&mut self, scr: Screen) {
        self.go_screen_inner(scr, false, false);
    }

    /// Enter `Screen::CarPlay` straight from pure `#000000` Door-Open Stealth Pre-Wake dark
    /// (`0` Home frames, `0` wake spark, `0` Top Bar / outgoing Home dissolve) using the same
    /// `320 ms easeOutCubic` (`1.12x -> 1.00x`, `fade_from_dark = 1.0`) obsidian lift as
    /// Boot Veil -> CarPlay, phase-locked with hardware PWM `0 -> 100% / 320 ms`.
    fn go_screen_from_dark_into_carplay(&mut self) {
        self.go_screen_inner(Screen::CarPlay, false, false);
        self.cp_launch
            .transition
            .begin_enter_from_obsidian(Screen::Home);
        self.springs.home_w.snap(0.0);
        self.springs.set_w.snap(0.0);
        self.springs.fm_w.snap(0.0);
        self.springs.maps_w.snap(0.0);
        self.springs.vehicle_w.snap(0.0);
        self.springs.standby_w.snap(0.0);
        self.springs.cp_w.snap(0.0);
        self.frame.screen_w = [0.0, 0.0, 0.0];
        self.frame.maps_w = 0.0;
        self.frame.vehicle_w = 0.0;
        self.frame.standby_w = 0.0;
        self.frame.carplay.w = 0.0;
        self.sync_frame_immediate();
    }

    /// Stateful OS-switcher return from CarPlay (Long-Press Home / Favorites toggle / CarPlay OEM
    /// return icon / Accessory screen yield): restores the exact saved `carplay_return_target`
    /// (screen + `home_idx` + Settings/Vehicle subpage) without clobbering `home_idx` back to Stop 0.
    ///
    /// Programmatic `KodoInput::ToggleReturnFromCarPlay` is driven directly by `GuestSubsystems`
    /// (which already calls `sync_local_screen_owner`), so keep `emit_focus_actions = false`
    /// (matching `KodoInput::GoScreen`) to prevent a duplicate `KodoAction::ReturnFromCarPlay`
    /// echo into `cprxd` (non-echo contract).
    pub(crate) fn return_from_carplay_stateful(&mut self) {
        self.return_from_carplay_stateful_inner(false);
    }

    pub(crate) fn return_from_carplay_stateful_inner(&mut self, emit_focus_actions: bool) {
        if !self.sleep.is_awake() {
            self.set_awake(true);
        }
        if self.screen == Screen::Reverse {
            if !self.reverse.hw_engaged {
                let target = self.prev_screen;
                self.exit_reverse_to(target);
            }
            return;
        }
        if self.screen != Screen::CarPlay {
            if self.is_lifecycle_op_blocking_input() {
                return;
            }
            if self.modals.is_open() {
                self.cancel_confirm();
                return;
            }
        }
        self.disarm_boot_auto_launch();
        let saved = self.cp_launch.return_target;
        let dest = match saved.screen {
            Screen::CarPlay | Screen::CarPlayStandby | Screen::Reverse => Screen::Home,
            other => other,
        };
        let clamped_home_idx = saved
            .home_idx
            .min(super::HOME_ITEMS.len().saturating_sub(1));
        self.home_idx = clamped_home_idx;
        if dest != Screen::Home {
            // Preserve Home carousel position silently without animating the Home strip on subpage restore.
            self.springs.home_scroll.snap(clamped_home_idx as f32);
            self.springs.dot_lead.snap(clamped_home_idx as f32);
            self.springs.dot_trail.snap(clamped_home_idx as f32);
        }
        self.go_screen_inner(dest, emit_focus_actions, true);
    }

    fn go_screen_inner(&mut self, scr: Screen, emit_focus_actions: bool, preserve_home_idx: bool) {
        if !self.sleep.is_awake() {
            self.set_awake(true);
        }
        let prev_screen = self.screen;
        let was_carplay = prev_screen == Screen::CarPlay;
        let was_standby = prev_screen == Screen::CarPlayStandby;
        self.cp_launch.pending_foreground = false;

        if scr == Screen::CarPlay && !was_carplay {
            self.cp_launch.enter_vehicle_3d_scene = (prev_screen != Screen::Reverse)
                .then(|| self.resolve_native_vehicle_3d_scene(prev_screen));
        } else if scr != Screen::CarPlay && scr != Screen::Reverse {
            self.cp_launch.enter_vehicle_3d_scene = None;
        }

        if scr != prev_screen {
            self.prepare_screen_departure(prev_screen, scr);
        }
        self.transition_carplay_on_go_screen(prev_screen, scr);

        if was_standby && scr != Screen::CarPlayStandby && scr != Screen::Reverse {
            if self.bt.standby_mode == StandbyMode::Pairing
                && !matches!(
                    self.bt.pairing_dismiss,
                    PairingDismissHold::FromStandby { .. }
                )
                && !matches!(self.bt.pairing, BtPairingSession::Idle)
                && self.springs.standby_w.v > 0.01
            {
                self.bt.pairing_dismiss = PairingDismissHold::FromStandby {
                    session: self.bt.pairing,
                };
            }
            self.stop_pairing_if_active();
        }
        if prev_screen == Screen::Maps && scr != Screen::Maps {
            self.clear_map_drag_inertia();
        }
        // Short-press / non-stateful return from CarPlay or Standby lands on Home Stop 0;
        // stateful Long-Press Home (`preserve_home_idx == true`) keeps the exact saved stop!
        if !preserve_home_idx {
            if (was_carplay || was_standby) && scr == Screen::Home {
                self.home_idx = HOME_STOP_CARPLAY;
            }
            if scr == Screen::Maps {
                self.home_idx = HOME_STOP_MAPS;
            }
            if scr == Screen::Vehicle {
                self.home_idx = HOME_STOP_VEHICLE;
            }
        }
        self.screen = scr;
        self.sync_nav_stack_for_screen(scr);

        // When exiting CarPlay directly onto a native screen (e.g. Long-Press Home -> Settings),
        // snap all atmospheric mist/camera/focus/color springs to the destination's settled values
        // so `MIST_FRAG` never replays a `cam_z: 0 -> 2` zoom/ribbon/focus fly-in behind the fade!
        if was_carplay && scr != Screen::CarPlay && scr != Screen::Reverse {
            self.snap_mist_state_for_screen(scr);
        }

        if emit_focus_actions {
            if scr == Screen::CarPlay && !was_carplay {
                self.push_action(KodoAction::FocusCarPlay {
                    deep_link_maps: false,
                });
            } else if was_carplay && scr != Screen::CarPlay && scr != Screen::Reverse {
                self.push_action(KodoAction::ReturnFromCarPlay);
            }
        }
    }

    fn prepare_screen_departure(&mut self, prev_screen: Screen, scr: Screen) {
        self.set_scroll_inertia_vy = 0.0;
        self.collapse_expanded_phone(true);
        if prev_screen == Screen::Settings {
            self.modals.dismiss_matching(|k| {
                matches!(
                    k,
                    super::ConfirmKind::AutoScreenOffInfo { .. }
                        | super::ConfirmKind::ForgetHomeWifi
                )
            });
            self.abort_dev_wifi_qr_if_active(None);
        }
        if prev_screen == Screen::Settings && scr != Screen::Reverse {
            let preserve_for_standby_pairing = scr == Screen::CarPlayStandby
                && self.bt.standby_mode == StandbyMode::Pairing
                && self.bt.pairing_origin_screen == Screen::Settings;
            if !preserve_for_standby_pairing {
                if let Some(group) = self.active_settings_group() {
                    if self.set_zone == SettingsZone::Adjust {
                        self.set_zone = SettingsZone::Pane;
                    }
                    if let Some(v_idx) = self.category_index(super::SettingCategoryId::Vehicle) {
                        self.set_cat_idx = v_idx;
                        self.set_row_idx = self.settings[v_idx]
                            .rows
                            .iter()
                            .position(|r| r.id == SettingRowId::VehicleGroup(group))
                            .unwrap_or(0);
                    } else {
                        self.set_row_idx = 0;
                    }
                    self.set_scroll_idx = 0;
                } else if self.nav_stack.top() == NavRoute::SettingsCarPlayWifi {
                    self.close_phones_from_wifi();
                    self.close_wifi_and_updates();
                } else if self.nav_stack.top() == NavRoute::SettingsWifi {
                    self.close_wifi_and_updates();
                } else if self.nav_stack.top() == NavRoute::SettingsDeveloper {
                    self.close_developer_options();
                }
            }
            self.settle_settings_sub_transition();
        }
        if scr == Screen::Home
            && matches!(
                self.bt.pairing_dismiss,
                PairingDismissHold::CrossScreen { .. }
            )
        {
            self.clear_pairing_dismiss_immediate();
        }
        if scr == Screen::CarPlayStandby
            && matches!(
                self.bt.pairing_dismiss,
                PairingDismissHold::FromStandby { .. }
            )
        {
            self.bt.pairing_dismiss = PairingDismissHold::None;
        }
        if scr != Screen::Home && scr != Screen::Reverse {
            if prev_screen == Screen::Home
                && self.horizon.is_pairing_open()
                && !matches!(
                    self.bt.pairing_dismiss,
                    PairingDismissHold::CrossScreen { .. }
                )
            {
                let latched = self.bt.pairing;
                self.stop_pairing_if_active();
                self.bt.pairing.clear_silently();
                self.bt.pairing_origin_screen = Screen::Home;
                self.horizon.close();
                if self.springs.home_w.v > 0.01 {
                    self.bt.pairing_dismiss = PairingDismissHold::CrossScreen { session: latched };
                    self.springs.dive_s.target = 1.0;
                    self.springs.pairing_morph_s.target = 1.0;
                } else {
                    self.bt.pairing_dismiss = PairingDismissHold::None;
                    self.springs.dive_s.snap(0.0);
                    self.springs.pairing_morph_s.snap(0.0);
                }
            } else {
                self.stop_pairing_if_active();
                if !matches!(
                    self.bt.pairing_dismiss,
                    PairingDismissHold::CrossScreen { .. }
                ) {
                    self.close_device_horizon(true);
                }
            }
        }
        if matches!(scr, Screen::Fm | Screen::Maps | Screen::Vehicle) {
            self.cp_launch.explicit_launch_pending = false;
        }
        if scr == Screen::Vehicle {
            self.vehicle_app.maint_editing = false;
            self.vehicle_app.maint_adjusting = false;
            self.warnings.detail_id = None;
            self.ensure_valid_vehicle_tab(true);
        }
    }

    fn transition_carplay_on_go_screen(&mut self, prev_screen: Screen, scr: Screen) {
        let was_carplay = prev_screen == Screen::CarPlay;
        if scr == Screen::CarPlay && !was_carplay {
            self.begin_carplay_entry_on_go_screen(prev_screen);
        } else if was_carplay && scr != Screen::CarPlay && scr != Screen::Reverse {
            self.begin_carplay_exit_on_go_screen(scr);
        } else if scr != Screen::CarPlay {
            self.cp_launch.transition.clear_entry_only();
            if scr != prev_screen {
                self.cp_launch.transition.clear_exit();
                if scr != Screen::Home && scr != Screen::Reverse {
                    self.dismiss_boot_veil_to_home(false, false);
                }
            }
        }
    }

    fn begin_carplay_entry_on_go_screen(&mut self, prev_screen: Screen) {
        self.cp_launch.boot_auto_launch_armed = false;
        let prev_cp_w = self.springs.cp_w.v.clamp(0.0, 1.0);
        if prev_screen != Screen::Reverse {
            let from_boot_veil = self.boot_veil.begin_exit_to_carplay();
            let return_screen = if prev_screen == Screen::CarPlayStandby {
                Screen::Home
            } else {
                prev_screen
            };
            self.cp_launch.return_target = CarPlayReturnTarget {
                screen: return_screen,
                home_idx: self.home_idx,
            };
            let snap_cp_w = self.cp_launch.transition.begin_enter(
                prev_screen,
                from_boot_veil,
                self.springs.cp_bg_vis.v,
                self.cp_launch.video_ready,
                prev_cp_w,
            );
            self.springs.cp_w.snap(snap_cp_w);
        } else {
            self.cancel_boot_veil_immediate();
            self.cp_launch.transition.begin_enter_from_reverse();
        }
        self.deny_ssh_auth_if_open();
        if self
            .modals
            .dismiss_non_critical_on_carplay(prev_screen == Screen::Reverse)
        {
            self.push_action(KodoAction::RespondSspConfirm { accepted: false });
        }
    }

    fn begin_carplay_exit_on_go_screen(&mut self, scr: Screen) {
        // Symmetric `320 ms easeOutCubic` CarPlay -> Greenlight exit:
        // snap destination native plane to `1.0` (zero 150 ms spring dead delay!) and glide
        // `cp_w: 1.0 -> 0.0` (with continuous mid-flight reversal if interrupted mid-entry).
        let prev_cp_w = self.springs.cp_w.v.clamp(0.0, 1.0);
        self.cancel_boot_veil_immediate();
        self.springs
            .home_w
            .snap(if scr == Screen::Home { 1.0 } else { 0.0 });
        self.springs
            .set_w
            .snap(if scr == Screen::Settings { 1.0 } else { 0.0 });
        self.springs
            .fm_w
            .snap(if scr == Screen::Fm { 1.0 } else { 0.0 });
        self.springs
            .maps_w
            .snap(if scr == Screen::Maps { 1.0 } else { 0.0 });
        self.springs
            .vehicle_w
            .snap(if scr == Screen::Vehicle { 1.0 } else { 0.0 });
        self.springs
            .standby_w
            .snap(if scr == Screen::CarPlayStandby {
                1.0
            } else {
                0.0
            });
        if scr == Screen::Home && self.carplay_live && self.home_idx == 0 {
            self.springs.cp_bg_vis.snap(1.0);
        }
        if self.cp_launch.transition.begin_exit(scr, prev_cp_w) {
            self.springs.cp_w.snap(0.0);
        }
    }

    /// Synchronize [`NavStack`] cleanly with a screen transition (`Screen::Reverse` is an FMVSS 111
    /// priority overlay and NEVER mutates or discards the underlying route stack).
    pub(crate) fn sync_nav_stack_for_screen(&mut self, scr: Screen) {
        match scr {
            Screen::Reverse => {}
            Screen::Home => self.nav_stack.reset_to(NavRoute::Home),
            Screen::CarPlay => self.nav_stack.reset_to(NavRoute::CarPlay),
            Screen::Fm => self.nav_stack.reset_to(NavRoute::Fm),
            Screen::Maps => self.nav_stack.reset_to(NavRoute::Maps),
            Screen::Vehicle => {
                if self.vehicle_app.tab == VehicleTab::Maintenance && self.vehicle_app.maint_editing
                {
                    let svc =
                        super::MaintenanceServiceId::from_index(self.vehicle_app.maint_focus_row);
                    self.nav_stack.reset_two_under_home(
                        NavRoute::Vehicle(VehicleTab::Maintenance),
                        NavRoute::VehicleMaintDetail(svc),
                    );
                } else if self.vehicle_app.tab == VehicleTab::Maintenance
                    && matches!(
                        self.nav_stack.top(),
                        NavRoute::VehicleWarningsList | NavRoute::VehicleWarningDetail(_)
                    )
                {
                    // Preserve active Warnings List / Detail hierarchy on in-place sync.
                } else {
                    self.nav_stack
                        .reset_to(NavRoute::Vehicle(self.vehicle_app.tab));
                }
            }
            Screen::Settings => {
                if !matches!(
                    self.nav_stack.top(),
                    NavRoute::SettingsWifi
                        | NavRoute::SettingsCarPlayWifi
                        | NavRoute::SettingsDeveloper
                        | NavRoute::SettingsDevWifiQr
                ) {
                    let cat_id = self.current_settings_cat_id();
                    self.nav_stack.reset_to(NavRoute::Settings(cat_id));
                }
                let row_len = self.active_settings_rows().len();
                self.set_row_idx = self.set_row_idx.min(row_len.saturating_sub(1));
                self.sync_settings_scroll(true);
            }
            Screen::CarPlayStandby => {
                if self.bt.standby_mode == StandbyMode::Pairing
                    && self.bt.pairing_origin_screen == Screen::Settings
                {
                    if self.nav_stack.top() == NavRoute::SettingsCarPlayWifi {
                        let _ = self.nav_stack.push(NavRoute::CarPlayStandby);
                    } else {
                        self.nav_stack.reset_two_under_home(
                            NavRoute::Settings(self.current_settings_cat_id()),
                            NavRoute::CarPlayStandby,
                        );
                    }
                } else {
                    self.nav_stack.reset_to(NavRoute::CarPlayStandby);
                }
            }
        }
    }

    pub(super) fn snap_mist_state_for_screen(&mut self, scr: Screen) {
        let dest_cam_z = if scr == Screen::Home { 1.0 } else { 2.0 };
        self.springs.cam_z.snap(dest_cam_z);
        let in_pane = 1.0 - self.springs.rail_act.v.clamp(0.0, 1.0);
        let dest_pitch = match scr {
            Screen::Home => 0.0,
            Screen::Settings => 0.07 + in_pane * 0.025,
            _ => 0.07,
        };
        self.springs.cam_roll.snap(0.0);
        self.springs.cam_yaw.snap(0.0);
        self.springs.cam_pitch.snap(dest_pitch);

        let set_layout = self.settings_list_layout();
        let cur_row_screen_y = (self.springs.row_y.v - self.springs.set_scroll_y.v)
            .clamp((set_layout.row_top - 34.0).max(80.0), 440.0);
        let (fx, fy) = match scr {
            Screen::Home => (400.0, 236.0),
            Screen::Maps => (400.0, if self.map.pack_loaded { 326.0 } else { 266.0 }),
            Screen::Vehicle => (
                if self.vehicle_app.zone == VehicleZone::Tabs {
                    self.springs.vehicle_tab_x.v
                } else {
                    400.0
                },
                if self.vehicle_app.zone == VehicleZone::Tabs {
                    98.0
                } else {
                    266.0
                },
            ),
            Screen::CarPlayStandby => (
                400.0,
                match self.bt.standby_mode {
                    StandbyMode::DeviceList => self.springs.standby_row_y.target,
                    StandbyMode::Pairing | StandbyMode::Fault => 266.0,
                },
            ),
            Screen::Settings => {
                if self.active_slider_norm().is_some() {
                    (
                        crate::layout::slider_expand_norm_to_x(self.springs.slider_norm.v),
                        cur_row_screen_y,
                    )
                } else if self.set_zone == SettingsZone::Rail {
                    (self.springs.cat_x.v, 102.0)
                } else {
                    (400.0, cur_row_screen_y)
                }
            }
            Screen::Fm => {
                let on_wave =
                    self.audio.source == AudioSource::Usb || self.audio.fm_mode == FmMode::FineTune;
                (
                    if on_wave {
                        self.springs.fm_needle_x.v
                    } else {
                        self.springs.fm_preset_x.v
                    },
                    if on_wave { 266.0 } else { 396.0 },
                )
            }
            Screen::CarPlay | Screen::Reverse => (self.springs.focus_x.v, self.springs.focus_y.v),
        };
        self.springs.focus_x.snap(fx);
        self.springs.focus_y.snap(fy);

        let cols = self.target_colors();
        self.springs.c_ar.snap(cols.col_a[0]);
        self.springs.c_ag.snap(cols.col_a[1]);
        self.springs.c_ab.snap(cols.col_a[2]);
        self.springs.c_br.snap(cols.col_b[0]);
        self.springs.c_bg.snap(cols.col_b[1]);
        self.springs.c_bb.snap(cols.col_b[2]);
    }
}
