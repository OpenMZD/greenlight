// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-1 `/run/mzd/hal.sock` lifecycle frame handlers: `HalFrame::Hello` reconnect/storage
//! adoption, `HalEvent::YieldDrmMaster`, `HalEvent::ShutdownRequested`, and `HalFrame::Ack`.

use super::boot_waterfall::flush_guest_storage_barrier;
use super::bt_pairing::cached_paired_devices_to_bt;
use super::ctx::SupervisorCtx;
use super::display_backend::DisplayBackend;
use super::power::{handle_hal_hello_guest_ready, send_shutdown_carplay_disconnect};
use super::settings_maint::{
    apply_user_maint_action_ack, enter_boot_menu_ack_error_notice,
    hydrate_kodo_and_subsys_from_settings, push_display_prefs_to_mzdd,
    reboot_stock_ack_error_notice,
};
use super::vehicle_echo::{send_hal_cmd_tracked, vehicle_setting_ack_error_notice};
use super::{FrameClock, STOP_REQUESTED};
use crate::mzd_adapter::mzd_hello_to_kodo_vehicle_state;
use greenlight_kodo::state::KodoInput;
use mzd_protocol::{
    AckStatus, DrmYieldReason, HalAck, HalCommand, HalHello, ShutdownReason, StateSnapshot,
};
use std::sync::atomic::Ordering;
use std::time::Instant;

impl SupervisorCtx {
    pub(super) fn handle_hal_hello(&mut self, hello: HalHello, clock: FrameClock) {
        if let Some(ref mut flusher) = self.async_storage {
            flusher.wait_idle();
        }
        let adopted_storage = self
            .storage
            .adopt_hello_storage(&hello.guest_storage.path, hello.guest_storage.quota_bytes);
        if adopted_storage {
            hydrate_kodo_and_subsys_from_settings(
                self.storage.settings(),
                &mut self.engine,
                &mut self.subsys,
            );
            if self.bt.devices.is_empty()
                && !self.storage.settings().cached_paired_devices.is_empty()
            {
                self.bt.devices =
                    cached_paired_devices_to_bt(&self.storage.settings().cached_paired_devices);
                self.bt.boot_cache.arm_cached_devices();
                if !self.boot.acc_on_reveal_emitted && !self.engine.frame().awake {
                    self.engine.arm_boot_veil_for_wake();
                }
            }
            self.last_1hz_sec = u64::MAX;
        }
        self.display_cache.last_max_vol = hello.max_volume.max(1);
        let was_not_guest_ready = !self.mzd.is_guest_ready_sent();
        if was_not_guest_ready {
            self.vehicle_echo_guard.clear_pending();
            self.hal.ack_tracker.clear();
            self.maint_sync.pending_cmds.clear();
            self.maint_sync.last_synced_plan = None;
            self.motion.ignition_observed = false;
            self.engine
                .handle_input(KodoInput::ClearVehicleWarnings, clock.elapsed_s);
        }
        let next_veh = mzd_hello_to_kodo_vehicle_state(&hello, &self.vehicle_state);
        self.subsys
            .on_bose_amp_changed(next_veh.bose_amp_present, clock.now_ms);
        if next_veh != self.vehicle_state {
            self.vehicle_state = next_veh;
            self.engine.handle_input(
                KodoInput::VehicleCapabilitiesUpdated(self.vehicle_state),
                clock.elapsed_s,
            );
        }
        let caps = self
            .backend
            .as_ref()
            .map_or(0, DisplayBackend::guest_ready_caps);
        handle_hal_hello_guest_ready(
            &mut self.mzd,
            &mut self.hal.ack_tracker,
            &mut self.backlight_scale,
            self.engine.frame(),
            self.motion.rev_hw,
            self.display_cache.last_night,
            caps,
        );
        if was_not_guest_ready || (adopted_storage && self.boot.deferred_boot_started) {
            push_display_prefs_to_mzdd(
                self.storage.settings(),
                &mut self.mzd,
                &mut self.hal.ack_tracker,
            );
        }
    }

    pub(super) fn handle_hal_yield_drm(
        &mut self,
        reason: DrmYieldReason,
        deadline_ms: u16,
        now: Instant,
    ) {
        gl_warn!(
            "MZD_YIELD_DRM_MASTER: reason={reason:?} deadline_ms={deadline_ms} -> dropping DRM master"
        );
        self.settle_for_drm_yield();
        if let Some(ref mut b) = self.backend
            && let Err(e) = b.drop_master()
        {
            gl_warn!("MZD_DROP_MASTER_FALLBACK_CLOSE: {e}");
            self.backend = None;
        }
        let yield_cmd_id = send_hal_cmd_tracked(
            &mut self.mzd,
            &mut self.hal.ack_tracker,
            HalCommand::DrmYielded,
        );
        self.drm_yield.begin_yield(reason, yield_cmd_id, now);
    }

    pub(super) fn handle_hal_shutdown(
        &mut self,
        reason: ShutdownReason,
        deadline_ms: u32,
        clock: FrameClock,
    ) {
        gl_log!(
            "MZD_SHUTDOWN_REQUESTED: reason={reason:?} deadline_ms={deadline_ms} -> disconnecting CarPlay & flushing $MZD_GUEST_DIR"
        );
        self.power_sync.on_shutdown_requested();
        self.subsys.set_audio_output_ready(false);
        self.subsys.on_sleep_or_dark();
        self.subsys.sync_post_idr_gate_to_engine(&mut self.engine);
        self.engine
            .handle_input(KodoInput::WakeSleep { awake: false }, clock.elapsed_s);
        if let Some(cmd) = self.backlight_scale.on_shutdown_reset() {
            let _ = send_hal_cmd_tracked(&mut self.mzd, &mut self.hal.ack_tracker, cmd);
        }
        let disc = send_shutdown_carplay_disconnect(self.continuity_bridge.as_mut(), clock.now_ms);
        self.subsys
            .on_shutdown_carplay_disconnect_sent(disc.sent_disconnect);
        if disc.unix_dropped {
            self.subsys
                .on_continuity_disconnected(clock.now_ms, &mut self.engine, clock.elapsed_s);
        }
        if !self.boot.drive_recorded_this_boot {
            let tel = self.engine.vehicle_telemetry();
            if let (Some(km), Some(l100)) = (tel.trip_distance_km(), tel.trip_avg_l_per_100km())
                && km >= 1.0
            {
                if self
                    .storage
                    .record_recent_drive(l100, km, tel.utc_day.unwrap_or(0))
                {
                    gl_log!("MZD_RECENT_DRIVE_RECORDED: dist_km={km:.2} l_per_100km={l100:.2}");
                }
                self.boot.drive_recorded_this_boot = true;
            }
        }
        if let Err(e) = flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage) {
            gl_warn!("MZD_GUEST_STORAGE_QUIESCE_ERR: {e}");
        }
        self.mzd.handle_shutdown_quiesce(&mut self.storage);
        if self.boot.exit_on_shutdown {
            STOP_REQUESTED.store(true, Ordering::SeqCst);
        }
    }

    pub(super) fn handle_hal_ack(
        &mut self,
        id: u32,
        ack: &HalAck,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) {
        let ack_cmd_label = self.hal.ack_tracker.take(id);
        if ack.status != AckStatus::Ok {
            gl_warn!(
                "MZD_HAL_CMD_NACK: id={id} cmd={} status={:?} detail={}",
                ack_cmd_label.unwrap_or("untracked"),
                ack.status,
                ack.detail
            );
        }
        self.drm_yield.on_hal_ack(id, snap, clock.now);
        if let Some((key, status, state_changed)) =
            self.vehicle_echo_guard
                .on_bcm_ack(&mut self.vehicle_state, id, ack.status)
        {
            gl_log!(
                "MZD_VEH_SETTING_ACK: id={id} key={} status={:?} detail={}",
                key.as_str(),
                status,
                ack.detail
            );
            if state_changed {
                self.engine.handle_input(
                    KodoInput::VehicleCapabilitiesUpdated(self.vehicle_state),
                    clock.elapsed_s,
                );
            }
            if status != AckStatus::Ok && !self.motion.rev_hw {
                self.engine.set_status_notice_for(
                    vehicle_setting_ack_error_notice(status, &ack.detail),
                    3.0,
                );
            }
        }
        if let Some((act, is_user)) = self.maint_sync.pending_cmds.remove(&id) {
            gl_log!(
                "MZD_MAINT_ACTION_ACK: id={id} action={} user={is_user} status={:?} detail={}",
                act.action,
                ack.status,
                ack.detail
            );
            if is_user
                && apply_user_maint_action_ack(
                    act,
                    ack,
                    self.motion.rev_hw,
                    clock.elapsed_s,
                    &mut self.engine,
                    &mut self.storage,
                )
            {
                self.sync_maint_cluster();
            }
        }
        self.handle_lifecycle_cmd_ack(id, ack);
    }

    fn handle_lifecycle_cmd_ack(&mut self, id: u32, ack: &HalAck) {
        if self.hal.pending_usb_update_cmd_id == Some(id) {
            self.hal.pending_usb_update_cmd_id = None;
            gl_log!(
                "MZD_USB_UPDATE_ACK: id={id} status={:?} detail={}",
                ack.status,
                ack.detail
            );
            if ack.status != AckStatus::Ok && !self.motion.rev_hw {
                let msg = if ack.status == AckStatus::BlockedByInterlock {
                    "Shift to Park to Update"
                } else if !ack.detail.is_empty() {
                    ack.detail.as_str()
                } else {
                    "USB action unavailable"
                };
                self.engine.set_status_notice_for(msg, 3.0);
            }
        }
        if self.hal.pending_boot_menu_cmd_id == Some(id) {
            self.hal.pending_boot_menu_cmd_id = None;
            gl_log!(
                "MZD_ENTER_BOOT_MENU_ACK: id={id} status={:?} detail={}",
                ack.status,
                ack.detail
            );
            if let Some(msg) = enter_boot_menu_ack_error_notice(ack.status, &ack.detail)
                && !self.motion.rev_hw
            {
                self.engine.set_status_notice_for(msg, 3.0);
            }
        }
        if self.hal.pending_reboot_stock_cmd_id == Some(id) {
            self.hal.pending_reboot_stock_cmd_id = None;
            gl_log!(
                "MZD_REBOOT_STOCK_ACK: id={id} status={:?} detail={}",
                ack.status,
                ack.detail
            );
            if let Some(msg) = reboot_stock_ack_error_notice(
                ack.status,
                &ack.detail,
                self.engine.system_lifecycle().live_usb_try,
            ) && !self.motion.rev_hw
            {
                self.engine.set_status_notice_for(msg, 3.0);
            }
        }
    }
}
