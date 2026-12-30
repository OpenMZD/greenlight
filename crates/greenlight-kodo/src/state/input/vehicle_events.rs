//! Vehicle telemetry, maintenance baseline, motion interlock, and ignition-cycle input handlers.

use mzd_protocol::{
    EEM_VALID_PULSES, EnergyEconomyEvent, IgnitionState, MAINT_VALID_OIL_DTR_ACTIVE,
    MaintenanceEvent, PowertrainTelemetry, VehicleDynamicsEvent, VehicleGear,
};

use super::super::{
    ConfirmKind, KodoAction, KodoEngine, KodoMaintenanceSchedules, NavRoute, RECENT_DRIVES_MAX,
    RecentDriveEntry, Screen, SettingsZone, VehicleTab,
};

impl KodoEngine {
    pub(super) fn handle_energy_economy_updated(&mut self, ev: EnergyEconomyEvent) {
        let was_ieloop = self.vehicle_app.tel.ieloop_equipped();
        if (ev.valid_mask & EEM_VALID_PULSES) != 0 {
            match self.vehicle_app.tel.trip_start_odo_pulse {
                None => self.vehicle_app.tel.trip_start_odo_pulse = Some(ev.odo_pulse_total),
                Some(start) if ev.odo_pulse_total < start => {
                    self.vehicle_app.tel.trip_start_odo_pulse = Some(ev.odo_pulse_total);
                }
                _ => {}
            }
            match self.vehicle_app.tel.trip_start_fuel_pulse {
                None => self.vehicle_app.tel.trip_start_fuel_pulse = Some(ev.fuel_pulse_total),
                Some(start) if ev.fuel_pulse_total < start => {
                    self.vehicle_app.tel.trip_start_fuel_pulse = Some(ev.fuel_pulse_total);
                }
                _ => {}
            }
        }
        self.vehicle_app.tel.skyline.ingest_pulses(&ev);
        self.vehicle_app.tel.eco = ev;
        let now_ieloop = self.vehicle_app.tel.ieloop_equipped();
        let in_vehicle = self.screen == Screen::Vehicle
            || matches!(
                self.nav_stack.top(),
                NavRoute::Vehicle(_)
                    | NavRoute::VehicleMaintDetail(_)
                    | NavRoute::VehicleWarningsList
                    | NavRoute::VehicleWarningDetail(_)
            );
        if now_ieloop && !was_ieloop && !in_vehicle {
            self.vehicle_app.tab = VehicleTab::IEloop;
        }
        self.ensure_valid_vehicle_tab(!in_vehicle);
        self.reconcile_economy_focus();
    }

    pub(super) fn handle_maintenance_updated(&mut self, ev: MaintenanceEvent) {
        self.vehicle_app.tel.maint = ev;
        let mut persist_needed = false;
        if (ev.valid_mask & MAINT_VALID_OIL_DTR_ACTIVE) != 0 {
            let ecu_flex = ev.oil_deterioration_active != 0;
            if self.vehicle_app.tel.maint_schedules.oil_flexible != ecu_flex {
                self.vehicle_app.tel.maint_schedules.oil_flexible = ecu_flex;
                // If ECU reports Fixed mode and the user never configured a Fixed Oil baseline,
                // keep Fixed Oil disabled rather than presenting an unconfigured schedule.
                if !ecu_flex
                    && self
                        .vehicle_app
                        .tel
                        .maint_schedules
                        .oil
                        .last_reset_odo_km
                        .is_none()
                    && self
                        .vehicle_app
                        .tel
                        .maint_schedules
                        .oil
                        .last_reset_utc_day
                        .is_none()
                {
                    self.vehicle_app.tel.maint_schedules.oil.enabled = false;
                }
                persist_needed = true;
            }
        }
        if persist_needed {
            self.push_action(KodoAction::MaintenanceSchedulesUpdated(
                self.vehicle_app.tel.maint_schedules,
            ));
        }
        // Only auto-enable the read-only Flexible Oil readout when `oil_flexible == true`, the
        // ECU broadcasts a valid live `oil_life_pct`, and the driver has not explicitly opted out
        // (`!oil_user_disabled`) — never auto-seeds fixed baselines or pushes cluster TX.
        if self.vehicle_app.tel.maint_schedules.oil_flexible
            && ev.oil_life_pct().is_some()
            && !self.vehicle_app.tel.maint_schedules.oil.enabled
            && !self.vehicle_app.tel.maint_schedules.oil_user_disabled
        {
            self.vehicle_app.tel.maint_schedules.oil.enabled = true;
        }
    }

    pub(super) fn handle_powertrain_updated(&mut self, pt: PowertrainTelemetry) {
        self.vehicle_app.tel.powertrain.merge_from(&pt);
        if let Some(raw_fuel) = pt.fuel_level_raw {
            self.vehicle_app.tel.ingest_fuel_level_raw(raw_fuel);
        }
    }

    pub(super) fn handle_vehicle_dynamics_updated(&mut self, ev: VehicleDynamicsEvent) {
        self.vehicle_app.tel.dynamics = if ev.valid_mask == 0 {
            VehicleDynamicsEvent::default()
        } else {
            ev
        };
    }

    pub(super) fn handle_utc_day_updated(&mut self, day: Option<u32>) {
        self.vehicle_app.tel.utc_day = day;
    }

    pub(super) fn handle_recent_drives_loaded(
        &mut self,
        entries: [RecentDriveEntry; RECENT_DRIVES_MAX],
        len: usize,
    ) {
        let n = len.min(RECENT_DRIVES_MAX);
        self.vehicle_app
            .tel
            .recent_drives
            .set_from_slice(&entries[..n]);
        self.reconcile_economy_focus();
    }

    pub(super) fn handle_maintenance_schedules_loaded(
        &mut self,
        mut sched: KodoMaintenanceSchedules,
    ) {
        sched.sanitize();
        self.vehicle_app.tel.maint_schedules = sched;
    }

    pub(super) fn handle_oil_monitor_mode_reverted(&mut self, prev_flexible: bool) {
        self.vehicle_app.tel.maint_schedules.oil_flexible = prev_flexible;
        let svc = super::super::vehicle::MaintenanceServiceId::from_index(
            self.vehicle_app.maint_focus_row,
        );
        let (_, next_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
        self.vehicle_app.maint_edit_row = self
            .vehicle_app
            .maint_edit_row
            .min(next_count.saturating_sub(1));
        self.vehicle_app.maint_adjusting = false;
    }

    pub(super) fn handle_vehicle_motion_updated(
        &mut self,
        speed_kph_x10: u16,
        gear: VehicleGear,
        parking_brake: bool,
    ) {
        self.vehicle_app.tel.speed_kph_x10 = speed_kph_x10;
        self.vehicle_app.tel.gear = gear;
        self.vehicle_app.tel.parking_brake = parking_brake;
        self.lifecycle.safety.speed_kph_x10 = speed_kph_x10;
        self.lifecycle.safety.parked = speed_kph_x10 == 0
            && !matches!(
                gear,
                VehicleGear::Drive | VehicleGear::Low | VehicleGear::Reverse
            );
        if self.is_vehicle_unparked_for_interlock() {
            self.handle_dev_motion_interlock();
            self.vehicle_app.maint_adjusting = false;
            self.modals.dismiss_matching(|k| {
                matches!(
                    k,
                    ConfirmKind::UsbOsBundlePrompt { .. }
                        | ConfirmKind::UsbKeyPrompt { .. }
                        | ConfirmKind::UsbUpdateConfirm { .. }
                        | ConfirmKind::MaintenanceReset { .. }
                )
            });
            // If driver was mid-Adjust on a parked-only Vehicle setting and shifted into
            // Drive or rolled forward, exit Adjust cleanly!
            if self.screen == Screen::Settings
                && self.set_zone == SettingsZone::Adjust
                && let Some(row) = self.active_settings_rows().get(self.set_row_idx)
                && self.setting_row_disabled_badge(row.id).is_some()
            {
                self.set_zone = SettingsZone::Pane;
            }
        } else {
            self.maybe_present_usb_os_bundle_prompt();
        }
    }

    pub(super) fn handle_ignition_state_changed(&mut self, ignition: IgnitionState) {
        self.vehicle_app.tel.ignition = ignition;
        if ignition != IgnitionState::Run {
            self.vehicle_app.maint_adjusting = false;
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::MaintenanceReset { .. }));
        }
        if ignition == IgnitionState::Run {
            self.warnings.ignition_run_observed = true;
            if self.warnings.critical_ack_reset_on_next_run {
                self.warnings.critical_ack_reset_on_next_run = false;
                self.warnings.critical_acked_mask = 0;
                self.sync_critical_warning_modal();
            }
        } else if matches!(ignition, IgnitionState::Off | IgnitionState::Acc)
            && self.warnings.ignition_run_observed
        {
            // Defer clearing the critical-warning acknowledgment set until the next
            // `IgnitionState::Run` so engine shutdown (`Run -> Off` or `Run -> Acc -> Off`)
            // never spuriously re-pops already-acknowledged telltales, cranking
            // (`Run -> Start -> Run`) never re-alerts, and initial ACC-only boot never
            // double-alerts on first start, while `Run -> Off -> Run`,
            // `Run -> Acc -> Off -> Run`, `Run -> Acc -> Run`, and aborted re-cranks
            // (`Run -> Start -> Acc/Off -> Run`) all reset cleanly.
            self.warnings.critical_ack_reset_on_next_run = true;
        }
        if ignition != IgnitionState::Run
            && self.screen == Screen::Settings
            && self.set_zone == SettingsZone::Adjust
            && let Some(row) = self.active_settings_rows().get(self.set_row_idx)
            && self.setting_row_disabled_badge(row.id).is_some()
        {
            self.set_zone = SettingsZone::Pane;
        }
    }
}
