//! Read-only Vehicle Warnings aggregation, Critical alert modal sync, and List/Detail navigation.

use mzd_protocol::{BodyLightingWipersEvent, SafetyAdasEvent, VehicleWarningsEvent};

use super::super::nav::NavRoute;
use super::super::warnings::{
    WarningId, active_critical_mask, build_active_warnings_snapshot, clamp_warnings_list_window,
    first_unacked_critical,
};
use super::super::{ConfirmKind, KodoEngine, Screen, VehicleTab, VehicleZone};

impl KodoEngine {
    /// Merge a normalized `EvtVehicleWarnings` (`0x0022`) snapshot (or reset when `valid_mask == 0`).
    pub(crate) fn apply_vehicle_warnings(&mut self, ev: VehicleWarningsEvent) {
        if ev.valid_mask == 0 {
            self.warnings.raw_vehicle = VehicleWarningsEvent::default();
        } else {
            self.warnings.raw_vehicle.merge_from(&ev);
        }
        self.recompute_warnings();
    }

    /// Merge a normalized `EvtSafetyAndAdas` (`0x001B`) snapshot (or reset when `valid_mask == 0`).
    pub(crate) fn apply_safety_adas(&mut self, ev: SafetyAdasEvent) {
        if ev.valid_mask == 0 {
            self.warnings.raw_safety_adas = SafetyAdasEvent::default();
        } else {
            self.warnings.raw_safety_adas.merge_from(&ev);
        }
        self.recompute_warnings();
    }

    /// Merge a normalized `EvtBodyLightingWipers` (`0x001A`) snapshot (or reset when `valid_mask == 0`).
    pub(crate) fn apply_body_lighting_wipers(&mut self, ev: BodyLightingWipersEvent) {
        if ev.valid_mask == 0 {
            self.warnings.raw_body_lighting = BodyLightingWipersEvent::default();
        } else {
            self.warnings.raw_body_lighting.merge_from(&ev);
        }
        self.vehicle_app.tel.body_lighting = self.warnings.raw_body_lighting;
        self.recompute_warnings();
    }

    /// Clear all cached warning snapshots and reset ignition-cycle acknowledgments cleanly
    /// (called on HAL disconnect/reconnect or ACC-off/sleep).
    pub(crate) fn clear_vehicle_warnings(&mut self) {
        self.warnings.clear_all();
        self.vehicle_app.tel.body_lighting = BodyLightingWipersEvent::default();
        self.vehicle_app.tel.dynamics = mzd_protocol::VehicleDynamicsEvent::default();
        if matches!(self.nav_stack.top(), NavRoute::VehicleWarningDetail(_)) {
            let _ = self.nav_stack.pop();
        }
        if self.modals.is_critical_active() {
            self.modals.clear_active();
            self.try_restore_paused_confirm();
        }
        self.sync_frame_immediate();
    }

    /// Recompute active warning bitmask, reconcile live List/Detail navigation without jumps or
    /// panics, reset CAN-cleared acknowledgment latches, and update any Critical modal takeover.
    fn recompute_warnings(&mut self) {
        let _ = self.warnings.recompute_mask();
        let snap = self.warnings.snapshot();
        let (_, _, vis_rows) = crate::layout::vehicle_warnings_list_metrics(snap.count());

        if let NavRoute::VehicleWarningDetail(cur_id) = self.nav_stack.top() {
            if let Some(pos) = snap.position(cur_id) {
                // Keep Detail pinned to the exact same `WarningId` even if sibling warnings arrived/cleared!
                let (idx, top) = clamp_warnings_list_window(
                    pos,
                    self.warnings.list_scroll_top,
                    snap.count(),
                    vis_rows,
                );
                self.warnings.list_idx = idx;
                self.warnings.list_scroll_top = top;
                self.warnings.detail_id = Some(cur_id);
            } else {
                // The currently viewed warning cleared on CAN: return cleanly to Warnings List.
                let _ = self.nav_stack.pop();
                self.warnings.detail_id = None;
                let (idx, top) = clamp_warnings_list_window(
                    self.warnings.list_idx,
                    self.warnings.list_scroll_top,
                    snap.count(),
                    vis_rows,
                );
                self.warnings.list_idx = idx;
                self.warnings.list_scroll_top = top;
            }
        } else {
            let (idx, top) = clamp_warnings_list_window(
                self.warnings.list_idx,
                self.warnings.list_scroll_top,
                snap.count(),
                vis_rows,
            );
            self.warnings.list_idx = idx;
            self.warnings.list_scroll_top = top;
            if let Some(cur_id) = self.warnings.detail_id
                && !snap.contains(cur_id)
            {
                self.warnings.detail_id = None;
            }
        }

        self.sync_critical_warning_modal();
        self.sync_frame_immediate();
    }

    /// Reconcile the Pass-3 Critical Warning Alert modal against active unacknowledged Critical
    /// warnings, Reverse preemption, sleep state, lifecycle ops, and paused lower-priority confirms.
    pub(crate) fn sync_critical_warning_modal(&mut self) {
        let can_show = !self.reverse.hw_engaged
            && self.screen != Screen::Reverse
            && self.sleep.is_awake()
            && !self.is_lifecycle_op_blocking_input();

        if let Some(ConfirmKind::CriticalWarning { id }) = self.modals.active() {
            let still_unacked_active = (self.warnings.active_mask & id.bit()) != 0
                && (self.warnings.critical_acked_mask & id.bit()) == 0;
            if !can_show {
                // Suppressed by Reverse / sleep / lifecycle op without marking acknowledged.
                self.modals.clear_active();
                return;
            }
            if !still_unacked_active {
                if let Some(next_id) = first_unacked_critical(
                    self.warnings.active_mask,
                    self.warnings.critical_acked_mask,
                ) {
                    self.open_confirm(ConfirmKind::CriticalWarning { id: next_id });
                } else {
                    self.modals.clear_active();
                    self.try_restore_paused_confirm();
                }
            }
            return;
        }

        if !can_show {
            return;
        }

        if let Some(next_id) =
            first_unacked_critical(self.warnings.active_mask, self.warnings.critical_acked_mask)
        {
            self.open_confirm(ConfirmKind::CriticalWarning { id: next_id });
        } else {
            self.try_restore_paused_confirm();
        }
    }

    /// Acknowledge a Critical warning dismissed from the Pass-3 modal (`OK`/`Back` vs `Details`).
    pub(crate) fn acknowledge_critical_warning(&mut self, id: WarningId, open_details: bool) {
        self.warnings.critical_acked_mask |= id.bit();
        if open_details {
            // Driver explicitly requested Details: mark all currently active Critical warnings
            // acknowledged so subsequent CAN heartbeats do not re-ambush the driver while reading
            // Warnings Detail (`1 / N` + `Prev / Next` exposes every active warning), while any
            // brand-new Critical rising edge or CAN-cleared-then-reasserted fault still alerts.
            self.warnings.critical_acked_mask |= active_critical_mask(self.warnings.active_mask);
            self.replace_paused_confirm(None);
            self.open_warning_detail_from_modal(id);
            self.sync_frame_immediate();
            return;
        }
        if let Some(next_id) =
            first_unacked_critical(self.warnings.active_mask, self.warnings.critical_acked_mask)
        {
            self.open_confirm(ConfirmKind::CriticalWarning { id: next_id });
        } else {
            self.modals.clear_active();
            self.try_restore_paused_confirm();
            self.sync_frame_immediate();
        }
    }

    /// Push `NavRoute::VehicleWarningsList` under `Vehicle(Maintenance)`.
    pub(crate) fn open_vehicle_warnings_list(&mut self) {
        self.vehicle_app.tab = VehicleTab::Maintenance;
        self.vehicle_app.zone = VehicleZone::Actions;
        self.vehicle_app.maint_focus_row = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
        self.vehicle_app.action_idx = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
        self.vehicle_app.maint_editing = false;
        self.vehicle_app.maint_adjusting = false;
        let snap = build_active_warnings_snapshot(
            self.warnings.active_mask,
            self.warnings.list_idx,
            self.warnings.list_scroll_top,
            None,
        );
        let (_, _, vis_rows) = crate::layout::vehicle_warnings_list_metrics(snap.count());
        let (idx, top) = clamp_warnings_list_window(
            self.warnings.list_idx,
            self.warnings.list_scroll_top,
            snap.count(),
            vis_rows,
        );
        self.warnings.list_idx = idx;
        self.warnings.list_scroll_top = top;
        self.warnings.detail_id = None;
        self.nav_stack.reset_two_under_home(
            NavRoute::Vehicle(VehicleTab::Maintenance),
            NavRoute::VehicleWarningsList,
        );
    }

    /// Push `NavRoute::VehicleWarningDetail(id)` under `VehicleWarningsList`.
    pub(crate) fn open_vehicle_warning_detail(&mut self, id: WarningId) {
        let snap = build_active_warnings_snapshot(
            self.warnings.active_mask,
            self.warnings.list_idx,
            self.warnings.list_scroll_top,
            Some(id),
        );
        let Some(pos) = snap.position(id) else {
            self.open_vehicle_warnings_list();
            return;
        };
        let (_, _, vis_rows) = crate::layout::vehicle_warnings_list_metrics(snap.count());
        let (idx, top) =
            clamp_warnings_list_window(pos, self.warnings.list_scroll_top, snap.count(), vis_rows);
        self.vehicle_app.tab = VehicleTab::Maintenance;
        self.vehicle_app.zone = VehicleZone::Actions;
        self.vehicle_app.maint_focus_row = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
        self.vehicle_app.action_idx = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
        self.vehicle_app.maint_editing = false;
        self.vehicle_app.maint_adjusting = false;
        self.warnings.list_idx = idx;
        self.warnings.list_scroll_top = top;
        self.warnings.detail_id = Some(id);
        self.nav_stack.reset_three_under_home(
            NavRoute::Vehicle(VehicleTab::Maintenance),
            NavRoute::VehicleWarningsList,
            NavRoute::VehicleWarningDetail(id),
        );
    }

    /// Navigate directly from a Critical Warning modal's `Details` button into
    /// `Vehicle -> Maintenance -> Warnings -> Detail(id)` (exiting CarPlay cleanly if active).
    pub(crate) fn open_warning_detail_from_modal(&mut self, id: WarningId) {
        self.disarm_boot_auto_launch();
        self.cp_launch.pending_foreground = false;
        self.vehicle_app.tab = VehicleTab::Maintenance;
        self.vehicle_app.zone = VehicleZone::Actions;
        self.vehicle_app.maint_focus_row = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
        self.vehicle_app.action_idx = crate::layout::VEHICLE_MAINT_WARNINGS_ROW;
        self.vehicle_app.maint_editing = false;
        self.vehicle_app.maint_adjusting = false;
        self.go_screen(Screen::Vehicle);
        self.open_vehicle_warning_detail(id);
    }

    /// Step Warnings List focus/scroll cursor by `delta` rows (`1..=39` supported cleanly).
    pub(crate) fn step_warnings_list(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let snap = self.warnings.snapshot();
        let len = snap.count();
        if len == 0 {
            return;
        }
        let (_, _, vis_rows) = crate::layout::vehicle_warnings_list_metrics(len);
        let next = ((self.warnings.list_idx as i32) + delta).clamp(0, (len - 1) as i32) as usize;
        let (idx, top) =
            clamp_warnings_list_window(next, self.warnings.list_scroll_top, len, vis_rows);
        self.warnings.list_idx = idx;
        self.warnings.list_scroll_top = top;
    }

    /// Scrub Prev / Next active warning right inside `NavRoute::VehicleWarningDetail` without backing out.
    pub(crate) fn step_warning_detail(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let snap = self.warnings.snapshot();
        let len = snap.count();
        if len <= 1 {
            return;
        }
        let cur_idx = self
            .warnings
            .detail_id
            .and_then(|id| snap.position(id))
            .unwrap_or(self.warnings.list_idx.min(len - 1));
        let next_idx = ((cur_idx as i32) + delta).rem_euclid(len as i32) as usize;
        let next_id = snap.as_slice()[next_idx];
        let (_, _, vis_rows) = crate::layout::vehicle_warnings_list_metrics(len);
        let (idx, top) =
            clamp_warnings_list_window(next_idx, self.warnings.list_scroll_top, len, vis_rows);
        self.warnings.list_idx = idx;
        self.warnings.list_scroll_top = top;
        self.warnings.detail_id = Some(next_id);
        self.nav_stack
            .replace_top(NavRoute::VehicleWarningDetail(next_id));
    }
}
