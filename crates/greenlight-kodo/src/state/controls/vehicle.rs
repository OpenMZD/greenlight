//! Native Vehicle App tab stepping, Economy chart toggle, and Maintenance schedule editor controls.

use super::super::nav::NavRoute;
use super::super::{
    EconomyChartView, EconomyDisplayMode, KM_PER_MILE, KodoAction, KodoEngine,
    KodoMaintenanceSchedules, MaintenanceAction, MaintenanceEditRowKind, MaintenanceServiceId,
    VehicleTab, VehicleZone,
};

impl KodoEngine {
    /// Ensure `vehicle_app.tab` is valid for the vehicle's equipment (never sits on hidden `i-ELOOP`).
    pub(crate) fn ensure_valid_vehicle_tab(&mut self, snap_spring: bool) {
        let has_ieloop = self.vehicle_has_ieloop();
        if !has_ieloop && self.vehicle_app.tab == VehicleTab::IEloop {
            self.vehicle_app.tab = VehicleTab::Maintenance;
            self.vehicle_app.action_idx = 0;
            self.vehicle_app.maint_editing = false;
            self.vehicle_app.maint_adjusting = false;
            if matches!(self.nav_stack.top(), NavRoute::Vehicle(VehicleTab::IEloop)) {
                self.nav_stack
                    .replace_top(NavRoute::Vehicle(VehicleTab::Maintenance));
            }
        }
        let tx = crate::layout::vehicle_tab_x_for(self.vehicle_app.tab.index(), has_ieloop);
        if snap_spring {
            self.springs.vehicle_tab_x.snap(tx);
        } else {
            self.springs.vehicle_tab_x.target = tx;
        }
    }

    /// Push `NavRoute::VehicleMaintDetail(svc)` onto `NavStack` and enter the inline drill-down editor.
    pub(crate) fn open_vehicle_maint_detail(&mut self, svc: MaintenanceServiceId) {
        self.vehicle_app.tab = VehicleTab::Maintenance;
        self.vehicle_app.zone = VehicleZone::Actions;
        self.vehicle_app.maint_focus_row = svc.index();
        self.vehicle_app.action_idx = svc.index();
        self.vehicle_app.maint_editing = true;
        self.vehicle_app.maint_edit_row = 0;
        self.vehicle_app.maint_adjusting = false;
        self.nav_stack.reset_two_under_home(
            NavRoute::Vehicle(VehicleTab::Maintenance),
            NavRoute::VehicleMaintDetail(svc),
        );
    }

    /// Pop `NavRoute::VehicleMaintDetail` back to `NavRoute::Vehicle(VehicleTab::Maintenance)`.
    pub(crate) fn close_vehicle_maint_detail(&mut self) {
        self.vehicle_app.maint_editing = false;
        self.vehicle_app.maint_adjusting = false;
        if matches!(self.nav_stack.top(), NavRoute::VehicleMaintDetail(_)) {
            let _ = self.nav_stack.pop();
        }
    }

    /// Switch active `Screen::Vehicle` tab cleanly, popping any open Maintenance or Warnings drill-down first.
    pub(crate) fn select_vehicle_tab(&mut self, tab: VehicleTab) {
        self.vehicle_app.tab = tab;
        self.vehicle_app.zone = VehicleZone::Tabs;
        self.vehicle_app.action_idx = 0;
        self.vehicle_app.maint_editing = false;
        self.vehicle_app.maint_adjusting = false;
        self.warnings.detail_id = None;
        self.nav_stack.reset_to(NavRoute::Vehicle(tab));
    }

    /// Toggle Economy tab lower chart view (`15-Min Skyline <-> Recent Drives`).
    pub(crate) fn toggle_vehicle_eco_chart_view(&mut self) {
        self.vehicle_app.eco_chart_view = match self.vehicle_app.eco_chart_view {
            EconomyChartView::Skyline15Min => EconomyChartView::RecentDrives,
            EconomyChartView::RecentDrives => EconomyChartView::Skyline15Min,
        };
    }

    /// Current rendered and interactive mode for `VehicleTab::Economy`.
    pub fn economy_display_mode(&self) -> EconomyDisplayMode {
        let unit = self.vehicle_app.tel.fuel_unit(&self.vehicle_state);
        self.vehicle_app.tel.economy_display_mode(unit)
    }

    /// Drop Commander focus from `VehicleZone::Tabs` into the active tab's interactive actions,
    /// staying cleanly in `Tabs` when the active tab has no rendered controls (`i-ELOOP` or
    /// `EconomyDisplayMode::SereneEmpty`).
    pub(crate) fn enter_vehicle_actions_from_tabs(&mut self) {
        match self.vehicle_app.tab {
            VehicleTab::IEloop => {}
            VehicleTab::Maintenance => {
                self.vehicle_app.zone = VehicleZone::Actions;
                self.vehicle_app.action_idx = self
                    .vehicle_app
                    .maint_focus_row
                    .min(crate::layout::VEHICLE_MAINT_ROW_COUNT - 1);
            }
            VehicleTab::Economy => match self.economy_display_mode() {
                EconomyDisplayMode::SereneEmpty => {}
                EconomyDisplayMode::SavedOnly => {
                    self.vehicle_app.zone = VehicleZone::Actions;
                    self.vehicle_app.action_idx = 1;
                }
                EconomyDisplayMode::Live => {
                    self.vehicle_app.zone = VehicleZone::Actions;
                    self.vehicle_app.action_idx = 0;
                }
            },
        }
    }

    /// Keep `VehicleTab::Economy` focus bound strictly to rendered actions after telemetry,
    /// saved-drive, or tab transitions (`SereneEmpty` -> `Tabs`, `SavedOnly` -> `action_idx = 1`).
    pub(crate) fn reconcile_economy_focus(&mut self) {
        if self.vehicle_app.tab != VehicleTab::Economy
            || self.vehicle_app.zone != VehicleZone::Actions
        {
            return;
        }
        match self.economy_display_mode() {
            EconomyDisplayMode::SereneEmpty => {
                self.vehicle_app.zone = VehicleZone::Tabs;
                self.vehicle_app.action_idx = 0;
            }
            EconomyDisplayMode::SavedOnly => {
                self.vehicle_app.action_idx = 1;
            }
            EconomyDisplayMode::Live => {
                self.vehicle_app.action_idx = self.vehicle_app.action_idx.min(1);
            }
        }
    }

    /// Activate one Concept C Maintenance inline drill-down row (`Toggle`, `Mode`, `Slider`, `Reset`).
    pub(crate) fn activate_maint_edit_row(&mut self, svc: MaintenanceServiceId, row_idx: usize) {
        let (rows, row_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
        if row_count == 0 {
            return;
        }
        let idx = row_idx.min(row_count - 1);
        self.vehicle_app.maint_edit_row = idx;
        match rows[idx] {
            MaintenanceEditRowKind::ToggleEnabled => {
                let slot = self.vehicle_app.tel.maint_schedules.slot_mut(svc);
                slot.enabled = !slot.enabled;
                let now_enabled = slot.enabled;
                if svc == MaintenanceServiceId::Oil {
                    self.vehicle_app.tel.maint_schedules.oil_user_disabled = !now_enabled;
                }
                if now_enabled {
                    let odo = self.vehicle_app.tel.powertrain.odometer_km;
                    let day = self.vehicle_app.tel.utc_day;
                    let _ = self
                        .vehicle_app
                        .tel
                        .maint_schedules
                        .auto_seed_baselines(odo, day);
                }
                let (_, next_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
                self.vehicle_app.maint_edit_row = self
                    .vehicle_app
                    .maint_edit_row
                    .min(next_count.saturating_sub(1));
                self.vehicle_app.maint_adjusting = false;
                self.push_action(KodoAction::MaintenanceSchedulesUpdated(
                    self.vehicle_app.tel.maint_schedules,
                ));
            }
            MaintenanceEditRowKind::CycleOilMode => {
                if let Some(badge) = self.maintenance_action_disabled_badge() {
                    let msg = match badge {
                        "Ignition Required" => "Switch Ignition to ON to change oil mode",
                        _ => "Shift to Park to change oil mode",
                    };
                    self.set_status_notice_for(msg, 3.0);
                    return;
                }
                let next_flex = !self.vehicle_app.tel.maint_schedules.oil_flexible;
                self.vehicle_app.tel.maint_schedules.oil_flexible = next_flex;
                let (_, next_count) = self.vehicle_app.tel.maint_schedules.edit_rows(svc);
                self.vehicle_app.maint_edit_row = self
                    .vehicle_app
                    .maint_edit_row
                    .min(next_count.saturating_sub(1));
                self.vehicle_app.maint_adjusting = false;
                // Wait for `mzdd` `AckStatus::Ok` before seeding fixed baselines, syncing the
                // cluster, or persisting `oil_flexible` into `settings.json` (so rejection leaves
                // `maint_schedules` bit-for-bit unchanged via `OilMonitorModeReverted`).
                self.push_action(KodoAction::MaintenanceAction(if next_flex {
                    MaintenanceAction::set_oil_monitor_flexible()
                } else {
                    MaintenanceAction::set_oil_monitor_fixed()
                }));
            }
            MaintenanceEditRowKind::DistanceSlider | MaintenanceEditRowKind::TimeSlider => {
                self.vehicle_app.maint_adjusting = !self.vehicle_app.maint_adjusting;
            }
            MaintenanceEditRowKind::ResetAction => {
                self.request_maint_service_reset(svc);
            }
        }
    }

    /// Step Concept C Maintenance Distance or Time slider by `delta` detents.
    pub(crate) fn step_maint_slider(
        &mut self,
        svc: MaintenanceServiceId,
        row_kind: MaintenanceEditRowKind,
        delta: i32,
    ) {
        if delta == 0 {
            return;
        }
        let imperial = self.vehicle_app.tel.is_imperial_units(&self.vehicle_state);
        match row_kind {
            MaintenanceEditRowKind::DistanceSlider => {
                let (min_u, max_u, step_u) =
                    KodoMaintenanceSchedules::distance_slider_bounds(svc, imperial);
                let slot = self.vehicle_app.tel.maint_schedules.slot_mut(svc);
                let cur_disp = if imperial {
                    ((slot.interval_km as f32 / KM_PER_MILE) / step_u as f32).round() as i32
                        * step_u as i32
                } else {
                    ((slot.interval_km as f32) / step_u as f32).round() as i32 * step_u as i32
                };
                let next_disp =
                    (cur_disp + delta * step_u as i32).clamp(min_u as i32, max_u as i32) as u32;
                let next_km = if imperial {
                    ((next_disp as f32) * KM_PER_MILE).round() as u32
                } else {
                    next_disp
                };
                if next_km != slot.interval_km {
                    slot.interval_km = next_km;
                    self.push_action(KodoAction::MaintenanceSchedulesUpdated(
                        self.vehicle_app.tel.maint_schedules,
                    ));
                }
            }
            MaintenanceEditRowKind::TimeSlider => {
                let (min_m, max_m, step_m) = KodoMaintenanceSchedules::time_slider_bounds();
                let slot = self.vehicle_app.tel.maint_schedules.slot_mut(svc);
                let next_m = (i32::from(slot.interval_months) + delta * i32::from(step_m))
                    .clamp(i32::from(min_m), i32::from(max_m)) as u8;
                if next_m != slot.interval_months {
                    slot.interval_months = next_m;
                    self.push_action(KodoAction::MaintenanceSchedulesUpdated(
                        self.vehicle_app.tel.maint_schedules,
                    ));
                }
            }
            MaintenanceEditRowKind::ToggleEnabled
            | MaintenanceEditRowKind::CycleOilMode
            | MaintenanceEditRowKind::ResetAction => {}
        }
    }

    /// Set Concept C Maintenance Distance or Time slider from a normalized touch position `0..=1`.
    pub(crate) fn set_maint_slider_norm(
        &mut self,
        svc: MaintenanceServiceId,
        row_kind: MaintenanceEditRowKind,
        norm: f32,
    ) {
        let u = norm.clamp(0.0, 1.0);
        let imperial = self.vehicle_app.tel.is_imperial_units(&self.vehicle_state);
        match row_kind {
            MaintenanceEditRowKind::DistanceSlider => {
                let (min_u, max_u, step_u) =
                    KodoMaintenanceSchedules::distance_slider_bounds(svc, imperial);
                let steps = ((max_u - min_u) / step_u.max(1)) as f32;
                let snapped = min_u + ((u * steps).round() as u32) * step_u;
                let next_km = if imperial {
                    ((snapped as f32) * KM_PER_MILE).round() as u32
                } else {
                    snapped
                };
                let slot = self.vehicle_app.tel.maint_schedules.slot_mut(svc);
                if next_km != slot.interval_km {
                    slot.interval_km = next_km;
                    self.push_action(KodoAction::MaintenanceSchedulesUpdated(
                        self.vehicle_app.tel.maint_schedules,
                    ));
                }
            }
            MaintenanceEditRowKind::TimeSlider => {
                let (min_m, max_m, _) = KodoMaintenanceSchedules::time_slider_bounds();
                let next_m = (f32::from(min_m) + u * f32::from(max_m - min_m)).round() as u8;
                let slot = self.vehicle_app.tel.maint_schedules.slot_mut(svc);
                if next_m != slot.interval_months {
                    slot.interval_months = next_m;
                    self.push_action(KodoAction::MaintenanceSchedulesUpdated(
                        self.vehicle_app.tel.maint_schedules,
                    ));
                }
            }
            MaintenanceEditRowKind::ToggleEnabled
            | MaintenanceEditRowKind::CycleOilMode
            | MaintenanceEditRowKind::ResetAction => {}
        }
    }

    /// Switch active tab inside `Screen::Vehicle` via Commander Rotate (in `Tabs` zone) or
    /// Left/Right bump, honoring trim-honest `ieloop_equipped()` gating (2-tab vs 3-tab, zero wrap).
    pub(super) fn step_vehicle_tab(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        self.ripple_energy = 1.0;
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        let has_ieloop = self.vehicle_has_ieloop();
        let min_tab = if has_ieloop { 0i32 } else { 1i32 };
        let cur = (self.vehicle_app.tab.index() as i32).max(min_tab);
        let clamped = (cur + delta).clamp(min_tab, 2) as usize;
        if clamped == self.vehicle_app.tab.index() {
            self.springs.vehicle_tab_x.vel += (delta as f32) * 320.0;
        } else {
            self.vehicle_app.tab = VehicleTab::from_index(clamped);
            self.vehicle_app.action_idx = 0;
            self.vehicle_app.maint_editing = false;
            self.vehicle_app.maint_adjusting = false;
            if self.vehicle_app.tab.action_count() == 0 {
                self.vehicle_app.zone = VehicleZone::Tabs;
            }
            self.reconcile_economy_focus();
            self.nav_stack
                .reset_to(NavRoute::Vehicle(self.vehicle_app.tab));
        }
    }
}
