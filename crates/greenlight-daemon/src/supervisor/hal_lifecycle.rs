// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-1 `/run/mzd/hal.sock` lifecycle frame handlers: `HalFrame::Hello` reconnect/storage
//! adoption, `HalEvent::YieldDrmMaster`, `HalEvent::ShutdownRequested`, and `HalFrame::Ack`.

use super::boot_waterfall::flush_guest_storage_barrier;
use super::bt_pairing::cached_paired_devices_to_bt;
use super::ctx::SupervisorCtx;
use super::power::{handle_hal_hello_guest_ready, send_shutdown_carplay_disconnect};
use super::settings_maint::{
    apply_user_maint_action_ack, hydrate_kodo_and_subsys_from_settings, push_display_prefs_to_mzdd,
};
use super::vehicle_echo::vehicle_setting_ack_error_notice;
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
        let prev_storage_dir = self.storage.dir().to_path_buf();
        let adopted_storage = self
            .storage
            .adopt_hello_storage(&hello.guest_storage.path, hello.guest_storage.quota_bytes);
        let storage_dir_changed = self.storage.dir() != prev_storage_dir;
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
                self.bt.hydrating_from_cache = true;
                self.bt.live_devices_authoritative = false;
                if !self.boot.acc_on_reveal_emitted && !self.engine.frame().awake {
                    self.engine.arm_boot_veil_for_wake();
                }
            }
            self.last_1hz_sec = u64::MAX;
        }
        self.display_cache.last_max_vol = hello.max_volume.max(1);
        let was_not_guest_ready = !self.hal.is_guest_ready_sent();
        if was_not_guest_ready {
            self.native_fm.reset_hal();
            self.bt.live_devices_authoritative = false;
            self.display_cache.last_hal_audio_output_ready = None;
            self.vehicle_echo_guard.clear_pending();
            self.hal.clear_ack_tracker();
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
        self.sync_fm_tuner_availability();
        let rev_hw = self.is_reverse_engaged();
        let caps = self.video.guest_ready_caps();
        {
            let (mzd, ack_tracker) = self.hal.parts_mut();
            handle_hal_hello_guest_ready(
                mzd,
                ack_tracker,
                &mut self.backlight_scale,
                self.engine.frame(),
                rev_hw,
                caps,
            );
        }
        if was_not_guest_ready || (adopted_storage && self.boot.deferred_boot_started) {
            let (mzd, ack_tracker) = self.hal.parts_mut();
            push_display_prefs_to_mzdd(self.storage.settings(), mzd, ack_tracker);
        }
        if storage_dir_changed {
            let out = self
                .dev_sync
                .adopt_state_dir(self.storage.dir().to_path_buf(), rev_hw);
            self.apply_dev_sync_outputs(out, clock);
        } else if was_not_guest_ready {
            let out = self.dev_sync.on_hal_hello_reconnected(rev_hw);
            self.apply_dev_sync_outputs(out, clock);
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
        let ext = super::video::VideoExternalRefs {
            engine: &self.engine,
            run_dir: self.hal.run_dir(),
            waterfall: &self.waterfall,
            ui_rec: &self.ui_rec,
        };
        // Settle pending flips and drop DRM master strictly BEFORE acknowledging `DrmYielded`
        // so Layer-1 `mzdd` never races our KMS FD when taking DRM master.
        self.video.prepare_and_drop_drm_master(ext);
        let yield_cmd_id = self.hal.send_hal(HalCommand::DrmYielded);
        self.video.begin_drm_yield(reason, yield_cmd_id, now);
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
        self.hal
            .fail_pending_apply_staged("System shutdown requested while verifying update.");
        let dev_out = self.dev_sync.on_shutdown_requested(reason);
        self.apply_dev_sync_outputs(dev_out, clock);
        self.subsys.set_audio_output_ready(false);
        self.engine
            .handle_input(KodoInput::WakeSleep { awake: false }, clock.elapsed_s);
        if let Some(cmd) = self.backlight_scale.on_shutdown_reset() {
            let _ = self.hal.send_hal(cmd);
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
        self.hal.handle_shutdown_quiesce(&mut self.storage);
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
        let ack_cmd_label = self.hal.take_ack_label(id);
        let handled_by_live_fm = if self.live_fm() {
            let handled = self
                .native_fm
                .on_ack(id, ack, clock.now_ms, &mut self.engine);
            if handled {
                self.sync_fm_tuner_availability();
            }
            handled
        } else {
            false
        };
        if ack.status != AckStatus::Ok {
            gl_warn!(
                "MZD_HAL_CMD_NACK: id={id} cmd={} status={:?} detail={}",
                ack_cmd_label.unwrap_or("untracked"),
                ack.status,
                ack.detail
            );
            if !handled_by_live_fm
                && matches!(
                    ack_cmd_label,
                    Some("TuneRadio" | "SeekRadio" | "ReleaseTuner")
                )
            {
                self.handle_non_live_fm_nack(ack.status);
            }
        }
        self.camera_mode_ack(id, ack);
        self.video.on_hal_ack(id, snap, clock.now);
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
            if status != AckStatus::Ok && !self.is_reverse_engaged() {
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
            let rev_hw = self.is_reverse_engaged();
            if is_user
                && apply_user_maint_action_ack(
                    act,
                    ack,
                    rev_hw,
                    clock.elapsed_s,
                    &mut self.engine,
                    &mut self.storage,
                )
            {
                self.sync_maint_cluster();
            }
        }
        let rev_hw = self.is_reverse_engaged();
        self.hal
            .handle_lifecycle_ack(id, ack, rev_hw, &mut self.engine);
    }
}
