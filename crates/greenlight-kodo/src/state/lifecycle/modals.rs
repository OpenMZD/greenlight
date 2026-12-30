//! Reusable Zero-Box Focus Confirmation Overlays and paused-modal restoration (#28, #54, #55).

use mzd_protocol::{MAINT_ACTION_RESET_AVG_FUEL, MaintenanceAction};

use super::super::{
    ConfirmKind, DevLiveSshState, KodoAction, KodoEngine, LifecycleOpKind, LifecycleOpState,
    MaintenanceServiceId, ModalOpenOutcome, Screen, SettingCategoryId, SettingsZone,
    SshAuthDecision, UsbKeyKind, UsbOsBundleUi, UsbUpdateMode,
};

impl KodoEngine {
    fn lock_confirm_targets(&mut self, kind: ConfirmKind, focus_idx: u8) {
        self.springs.confirm_focus_y.target =
            crate::layout::confirm_action_y(kind.action_count(), focus_idx);
        self.springs.confirm_danger.target = kind.beam_danger_target(focus_idx);
    }

    fn sync_active_confirm_targets(&mut self) {
        if let Some(kind) = self.modals.active() {
            let focus_idx = self.modals.focus_idx();
            self.lock_confirm_targets(kind, focus_idx);
        }
    }

    pub(crate) fn set_confirm_focus_idx(&mut self, idx: u8) {
        self.modals.set_focus_idx(idx);
        self.sync_active_confirm_targets();
    }

    pub(crate) fn step_confirm_focus(&mut self, delta: i32) {
        self.modals.step_focus(delta);
        self.sync_active_confirm_targets();
    }

    /// Open the Reusable Zero-Box Focus Confirmation Overlay (0 ms preempted by hardware Reverse!).
    pub fn open_confirm(&mut self, kind: ConfirmKind) {
        if self.reverse.hw_engaged && !matches!(kind, ConfirmKind::SspPasskey { .. }) {
            if let ConfirmKind::ApproveSshKey(prompt) = kind {
                self.push_action(KodoAction::RespondDevSshAuth {
                    request_id: prompt.request_id,
                    decision: SshAuthDecision::Deny,
                });
            }
            return;
        }
        let prev_active_ssh = match self.modals.active() {
            Some(ConfirmKind::ApproveSshKey(p)) => Some(p.request_id),
            _ => None,
        };
        let prev_paused_ssh = match self.modals.paused() {
            Some(ConfirmKind::ApproveSshKey(p)) => Some(p.request_id),
            _ => None,
        };
        let outcome = self.modals.open(kind);
        let modals_after = self.modals;
        let still_present = |id: u64| {
            matches!(modals_after.active(), Some(ConfirmKind::ApproveSshKey(p)) if p.request_id == id)
                || matches!(modals_after.paused(), Some(ConfirmKind::ApproveSshKey(p)) if p.request_id == id)
        };
        if let Some(old_id) = prev_active_ssh
            && !still_present(old_id)
        {
            self.push_action(KodoAction::RespondDevSshAuth {
                request_id: old_id,
                decision: SshAuthDecision::Deny,
            });
        }
        if let Some(old_id) = prev_paused_ssh
            && Some(old_id) != prev_active_ssh
            && !still_present(old_id)
        {
            self.push_action(KodoAction::RespondDevSshAuth {
                request_id: old_id,
                decision: SshAuthDecision::Deny,
            });
        }
        match outcome {
            ModalOpenOutcome::ParkedBehindCritical {
                decline_superseded_ssp,
            } => {
                if decline_superseded_ssp {
                    self.push_action(KodoAction::RespondSspConfirm { accepted: false });
                }
            }
            ModalOpenOutcome::Opened {
                default_focus_idx,
                decline_superseded_ssp,
            } => {
                if decline_superseded_ssp {
                    self.push_action(KodoAction::RespondSspConfirm { accepted: false });
                }
                // Any blocking confirmation modal immediately yields the Boot Veil so the modal
                // renders cleanly over the underlying plane.
                self.cancel_boot_veil_immediate();
                // Cancel any in-flight Home/Map finger drag cleanly so async modals never pin scroll springs.
                self.home_drag.clear();
                self.map.dragging = false;
                self.drag = None;
                self.springs
                    .confirm_focus_y
                    .snap(crate::layout::confirm_action_y(
                        kind.action_count(),
                        default_focus_idx,
                    ));
                self.springs
                    .confirm_danger
                    .snap(kind.beam_danger_target(default_focus_idx));
                self.sync_frame_immediate();
            }
        }
    }

    /// Close any open confirmation overlay cleanly (emitting `RespondSspConfirm { accepted: false }` if SSP).
    pub fn cancel_confirm(&mut self) {
        self.modals.clear_committed_dismiss();
        if let Some((kind, focus_idx)) = self.modals.take_active() {
            self.lock_confirm_targets(kind, focus_idx);
            match kind {
                ConfirmKind::SspPasskey { .. } => {
                    self.push_action(KodoAction::RespondSspConfirm { accepted: false });
                }
                ConfirmKind::ApproveSshKey(prompt) => {
                    self.push_action(KodoAction::RespondDevSshAuth {
                        request_id: prompt.request_id,
                        decision: SshAuthDecision::Deny,
                    });
                }
                ConfirmKind::UsbKeyPrompt { .. } => {
                    self.usb_prompts.key_prompt_dismissed = true;
                }
                ConfirmKind::UsbOsBundlePrompt { bundle } => {
                    self.usb_prompts.os_bundle_dismissed_fp = Some(bundle.fingerprint);
                }
                ConfirmKind::CriticalWarning { id } => {
                    self.acknowledge_critical_warning(id, false);
                    return;
                }
                ConfirmKind::RebootToStock
                | ConfirmKind::ClearPairings
                | ConfirmKind::UsbUpdateConfirm { .. }
                | ConfirmKind::MaintenanceReset { .. }
                | ConfirmKind::AutoScreenOffInfo { .. }
                | ConfirmKind::ForgetHomeWifi => {}
            }
            self.sync_critical_warning_modal();
        }
        self.sync_frame_immediate();
    }

    pub(crate) fn confirm_focused_overlay(&mut self) {
        let Some((kind, focus_idx)) = self.modals.take_active() else {
            return;
        };
        // Lock beam & danger spring targets onto the chosen item and arm the 85 ms visual
        // confirmation beat so fast taps visibly select and shift the item as it dissolves.
        self.lock_confirm_targets(kind, focus_idx);
        self.modals.arm_committed_dismiss(focus_idx);
        let accepted = focus_idx > 0;
        match kind {
            ConfirmKind::SspPasskey { .. } => {
                self.push_action(KodoAction::RespondSspConfirm { accepted });
            }
            ConfirmKind::RebootToStock => {
                if accepted {
                    self.confirm_reboot_to_stock();
                }
            }
            ConfirmKind::ClearPairings => {
                if accepted {
                    self.bt.connecting_hold = None;
                    self.bt.just_paired_hint = false;
                    self.clear_preferred_primary();
                    self.push_action(KodoAction::RequestClearPairings);
                }
            }
            ConfirmKind::UsbKeyPrompt { kind: usb_kind, .. } => {
                self.usb_prompts.key_prompt_dismissed = true;
                if accepted {
                    self.confirm_usb_key_prompt(usb_kind);
                }
            }
            ConfirmKind::UsbUpdateConfirm { .. } => {
                if accepted {
                    self.confirm_usb_update();
                }
            }
            ConfirmKind::UsbOsBundlePrompt { bundle } => {
                self.confirm_usb_os_bundle(bundle, focus_idx);
            }
            ConfirmKind::MaintenanceReset {
                action, service, ..
            } => {
                if accepted {
                    self.confirm_maintenance_reset(action, service);
                }
            }
            ConfirmKind::CriticalWarning { id } => {
                self.acknowledge_critical_warning(id, accepted);
                return;
            }
            ConfirmKind::AutoScreenOffInfo { pending_idx } => {
                if accepted {
                    self.commit_auto_screen_off_cycle(pending_idx);
                }
            }
            ConfirmKind::ForgetHomeWifi => {
                if accepted {
                    self.confirm_forget_home_wifi();
                }
            }
            ConfirmKind::ApproveSshKey(prompt) => {
                let decision = match focus_idx {
                    1 => SshAuthDecision::AllowOnce,
                    2 => SshAuthDecision::AlwaysAllow,
                    _ => SshAuthDecision::Deny,
                };
                self.push_action(KodoAction::RespondDevSshAuth {
                    request_id: prompt.request_id,
                    decision,
                });
            }
        }
        self.sync_critical_warning_modal();
        self.sync_frame_immediate();
    }

    fn confirm_reboot_to_stock(&mut self) {
        if let Some(reason) = self.effective_interlock_block(LifecycleOpKind::RebootToStock) {
            self.set_status_notice_for(reason.notice_text(LifecycleOpKind::RebootToStock), 3.0);
        } else {
            // Do NOT paint a transient ~200-500 ms "Restarting…" / "Returning…" notice right
            // before `mzdd` blanks LVDS and reboots; keep the UI calm until hardware blank.
            self.push_action(KodoAction::RequestRebootToStock);
        }
    }

    fn confirm_usb_key_prompt(&mut self, usb_kind: UsbKeyKind) {
        match usb_kind {
            UsbKeyKind::Update => self.confirm_usb_update(),
            UsbKeyKind::Reinstall => {
                if let Some(sys_idx) = self.category_index(SettingCategoryId::System) {
                    self.set_cat_idx = sys_idx;
                    self.set_row_idx = 0;
                    self.set_scroll_idx = 0;
                    self.set_zone = SettingsZone::Pane;
                    self.disarm_boot_auto_launch();
                    self.go_screen(Screen::Settings);
                    self.sync_settings_scroll(true);
                }
            }
        }
    }

    fn confirm_usb_update(&mut self) {
        if let Some(reason) = self.effective_interlock_block(LifecycleOpKind::UsbUpdate) {
            self.set_status_notice_for(reason.notice_text(LifecycleOpKind::UsbUpdate), 3.0);
        } else {
            self.lifecycle.op_state = LifecycleOpState::InProgress {
                op: LifecycleOpKind::UsbUpdate,
                progress_pct: None,
            };
            self.push_action(KodoAction::RequestUsbUpdate);
        }
    }

    fn confirm_usb_os_bundle(&mut self, bundle: UsbOsBundleUi, focus_idx: u8) {
        match focus_idx {
            0 => {
                // Cancel: dismiss modal cleanly until USB stick is removed or swapped.
                self.usb_prompts.os_bundle_dismissed_fp = Some(bundle.fingerprint);
            }
            1 => {
                // Try: non-destructive RAM boot from USB (still requires parked & non-Reverse).
                if let Some(reason) = self.effective_usb_bundle_interlock_block(false) {
                    self.set_status_notice_for(reason.notice_text(LifecycleOpKind::UsbUpdate), 3.0);
                } else {
                    self.usb_prompts.os_bundle_dismissed_fp = Some(bundle.fingerprint);
                    self.push_action(KodoAction::RequestUsbOsUpdate {
                        mode: UsbUpdateMode::Try,
                    });
                }
            }
            _ if bundle.can_install => {
                // Install: hand off directly to standalone `mzd-boot`'s confirmation screen.
                if let Some(reason) = self.effective_usb_bundle_interlock_block(true) {
                    self.set_status_notice_for(reason.notice_text(LifecycleOpKind::UsbUpdate), 3.0);
                } else {
                    self.usb_prompts.os_bundle_dismissed_fp = Some(bundle.fingerprint);
                    self.push_action(KodoAction::RequestUsbOsUpdate {
                        mode: UsbUpdateMode::Install,
                    });
                }
            }
            _ => {
                self.usb_prompts.os_bundle_dismissed_fp = Some(bundle.fingerprint);
            }
        }
    }

    fn confirm_maintenance_reset(
        &mut self,
        action: MaintenanceAction,
        service: Option<MaintenanceServiceId>,
    ) {
        if let Some(badge) = self.maintenance_action_disabled_badge() {
            let msg = match badge {
                "Ignition Required" => "Switch Ignition to ON to reset",
                _ => "Shift to Park to reset",
            };
            self.set_status_notice_for(msg, 3.0);
            return;
        }
        if action.action == MAINT_ACTION_RESET_AVG_FUEL {
            self.vehicle_app.tel.trip_start_odo_pulse =
                Some(self.vehicle_app.tel.eco.odo_pulse_total);
            self.vehicle_app.tel.trip_start_fuel_pulse =
                Some(self.vehicle_app.tel.eco.fuel_pulse_total);
            self.vehicle_app.tel.regen_wh_accum = 0.0;
            self.vehicle_app.tel.skyline.reset();
            self.vehicle_app.tel.eco_smooth.reset();
        }
        if let Some(svc) = service {
            let odo = self.vehicle_app.tel.powertrain.odometer_km;
            let day = self.vehicle_app.tel.utc_day;
            self.vehicle_app
                .tel
                .maint_schedules
                .reset_baseline(svc, odo, day);
            self.push_action(KodoAction::MaintenanceSchedulesUpdated(
                self.vehicle_app.tel.maint_schedules,
            ));
        }
        self.push_action(KodoAction::MaintenanceAction(action));
        self.set_status_notice_for("Reset sent to vehicle", 2.5);
    }

    pub(crate) fn replace_paused_confirm(&mut self, next: Option<ConfirmKind>) {
        let prev_paused_ssh = match self.modals.paused() {
            Some(ConfirmKind::ApproveSshKey(p)) => Some(p.request_id),
            _ => None,
        };
        if self.modals.replace_paused(next) {
            // Never leave an unresponded BlueZ SSP handshake dangling if superseded/dropped.
            self.push_action(KodoAction::RespondSspConfirm { accepted: false });
        }
        if let Some(old_id) = prev_paused_ssh
            && !matches!(next, Some(ConfirmKind::ApproveSshKey(p)) if p.request_id == old_id)
        {
            self.push_action(KodoAction::RespondDevSshAuth {
                request_id: old_id,
                decision: SshAuthDecision::Deny,
            });
        }
    }

    pub(super) fn try_restore_paused_confirm(&mut self) {
        if self.modals.is_open()
            || self.reverse.hw_engaged
            || self.screen == Screen::Reverse
            || !self.sleep.is_awake()
            || self.is_lifecycle_op_blocking_input()
        {
            return;
        }
        let Some(paused) = self.modals.take_paused() else {
            return;
        };
        let still_valid = match paused {
            ConfirmKind::SspPasskey { .. } | ConfirmKind::ClearPairings => true,
            ConfirmKind::RebootToStock => self
                .effective_interlock_block(LifecycleOpKind::RebootToStock)
                .is_none(),
            ConfirmKind::UsbKeyPrompt { kind, .. } => {
                self.lifecycle.usb_key.is_some()
                    && !self.lifecycle.is_moving_or_unparked()
                    && (kind == UsbKeyKind::Reinstall
                        || self
                            .effective_interlock_block(LifecycleOpKind::UsbUpdate)
                            .is_none())
            }
            ConfirmKind::UsbUpdateConfirm { .. } => {
                self.lifecycle.usb_key.is_some()
                    && self
                        .effective_interlock_block(LifecycleOpKind::UsbUpdate)
                        .is_none()
            }
            ConfirmKind::UsbOsBundlePrompt { bundle } => {
                !self.lifecycle.live_usb_try
                    && self.usb_prompts.os_bundle == Some(bundle)
                    && self.effective_usb_bundle_interlock_block(false).is_none()
            }
            ConfirmKind::MaintenanceReset { .. } => {
                self.maintenance_action_disabled_badge().is_none()
            }
            ConfirmKind::AutoScreenOffInfo { .. } => {
                self.screen == Screen::Settings && self.is_auto_screen_off_disabled()
            }
            ConfirmKind::ForgetHomeWifi => {
                self.screen == Screen::Settings && self.dev.enabled && self.dev.is_wifi_configured()
            }
            ConfirmKind::ApproveSshKey(_) => {
                !self.is_dev_parked_interlock_blocked()
                    && self.dev.live_ssh_state == DevLiveSshState::Active
            }
            ConfirmKind::CriticalWarning { .. } => false,
        };
        if still_valid {
            self.open_confirm(paused);
        } else if let ConfirmKind::ApproveSshKey(prompt) = paused {
            self.push_action(KodoAction::RespondDevSshAuth {
                request_id: prompt.request_id,
                decision: SshAuthDecision::Deny,
            });
        }
    }
}
