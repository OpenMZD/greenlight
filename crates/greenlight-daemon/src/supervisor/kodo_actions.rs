// SPDX-License-Identifier: GPL-3.0-or-later
//! 60 Hz `KodoEngine::step()` semantic action dispatch (`KodoAction` -> `mzdd` / `cprxd` /
//! storage), post-step outbox flushing, and 1 Hz housekeeping (clock, UTC day, USB library, flush).

use super::FrameClock;
use super::boot_waterfall::flush_guest_storage_barrier;
use super::ctx::SupervisorCtx;
use super::input_dispatch::compute_in_live_carplay_state;
use super::settings_maint::{apply_canonical_setting_change, volume_action_to_hal_cmds};
use super::vehicle_echo::send_hal_cmd_tracked;
use crate::guest_storage::AsyncGuestStorageFlusher;
use crate::kodo_host::PacedDmabufClient;
use crate::media;
use crate::pairing::{TimezoneChoice, format_local_clock_and_date};
use greenlight_carplay::ContinuityCommand;
use greenlight_kodo::state::{
    AudioSource, AudioStream as KodoAudioStream, ConfirmKind, KodoAction, KodoInput,
    KodoSettingValue, VolHudPhase,
};
use mzd_protocol::{
    HalCommand, MAINT_ACTION_SET_OIL_MONITOR_MODE, RadioBand, UsbUpdateMode, VehicleSettingValue,
};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

impl SupervisorCtx {
    /// Step 5j: Step 60 Hz Kodo spring physics, dispatch all semantic `KodoAction`s, flush
    /// post-step HUD/backlight/Continuity/HAL outboxes, and return updated `in_live_carplay`.
    pub(super) fn step_kodo_and_flush(
        &mut self,
        dt: f32,
        clock: FrameClock,
        screen_off: bool,
    ) -> bool {
        self.engine.step(dt, clock.elapsed_s);
        self.scratch.kodo_actions.clear();
        self.scratch
            .kodo_actions
            .extend(self.engine.drain_actions());
        let mut actions = std::mem::take(&mut self.scratch.kodo_actions);
        for act in actions.drain(..) {
            self.dispatch_kodo_action(act, clock);
        }
        self.scratch.kodo_actions = actions;
        self.flush_post_step_outboxes(clock);

        let carplay_live_post = self.subsys.modes.carplay_connected();
        let in_live_carplay = compute_in_live_carplay_state(
            &self.engine,
            self.motion.rev_hw,
            carplay_live_post,
            screen_off,
        );
        self.sync_hid_live_now(in_live_carplay);
        in_live_carplay
    }

    fn dispatch_kodo_action(&mut self, act: KodoAction, clock: FrameClock) {
        match act {
            KodoAction::FocusCarPlay { deep_link_maps } => {
                self.subsys.focus_carplay(
                    deep_link_maps,
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
            }
            KodoAction::ReturnFromCarPlay => {
                self.subsys
                    .return_from_carplay(clock.now_ms, &mut self.engine, clock.elapsed_s);
            }
            KodoAction::SetFmFrequencyKhz(freq_khz) => {
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::TuneRadio {
                        band: RadioBand::Fm,
                        freq_khz,
                    },
                );
            }
            KodoAction::SetAudioSource(src) => {
                if src != AudioSource::Usb
                    && let Some(ref mut ap) = self.usb_audio.player
                    && ap.is_playing()
                {
                    ap.stop();
                }
            }
            KodoAction::UsbSetPlaying(play) => {
                if let Some(ref mut ap) = self.usb_audio.player {
                    if play {
                        ap.play_index(self.engine.frame().usb_idx);
                    } else {
                        ap.pause();
                    }
                }
            }
            KodoAction::UsbSelectTrack(idx) => {
                if let Some(ref mut ap) = self.usb_audio.player {
                    ap.play_index(idx);
                }
            }
            KodoAction::SetVolume {
                stream,
                level,
                muted,
            } => {
                let (vol_cmd, mute_cmd) = volume_action_to_hal_cmds(
                    stream,
                    level,
                    muted,
                    self.display_cache.last_max_vol,
                    self.display_cache.last_latched_mzd_stream,
                );
                let _ = send_hal_cmd_tracked(&mut self.mzd, &mut self.hal.ack_tracker, vol_cmd);
                if let Some(mc) = mute_cmd {
                    let _ = send_hal_cmd_tracked(&mut self.mzd, &mut self.hal.ack_tracker, mc);
                }
            }
            KodoAction::SetNightTrim(step) => {
                let clamped = step.clamp(-5, 5);
                self.storage.settings_mut().night_trim_step = clamped;
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetNightTrimStep { step: clamped },
                );
            }
            KodoAction::SettingChanged {
                cat_idx,
                row_idx,
                value,
            } => {
                let (hal_cmd, force_clock) = apply_canonical_setting_change(
                    cat_idx,
                    row_idx,
                    value,
                    &mut self.storage,
                    &mut self.subsys,
                );
                if let Some(cmd) = hal_cmd {
                    let _ = send_hal_cmd_tracked(&mut self.mzd, &mut self.hal.ack_tracker, cmd);
                }
                if force_clock {
                    self.last_1hz_sec = u64::MAX;
                }
            }
            KodoAction::RetryCarPlay => {
                self.subsys
                    .push_continuity(ContinuityCommand::RequestKeyframe);
            }
            KodoAction::StartBtPairing
            | KodoAction::CancelBtPairing { .. }
            | KodoAction::ConnectPairedDevice(_)
            | KodoAction::DisconnectPairedDevice { .. }
            | KodoAction::CancelBtConnect
            | KodoAction::ForgetPairedDevice { .. }
            | KodoAction::RespondSspConfirm { .. }
            | KodoAction::RequestClearPairings => self.dispatch_bt_action(act, clock),
            KodoAction::SetAudioEq { .. }
            | KodoAction::SetVehicleSetting { .. }
            | KodoAction::SetHudBrightness { .. }
            | KodoAction::MaintenanceAction(_)
            | KodoAction::MaintenanceSchedulesUpdated(_) => {
                self.dispatch_vehicle_action(act, clock);
            }
            KodoAction::RequestRebootToStock
            | KodoAction::RequestEnterBootMenu
            | KodoAction::RequestUsbUpdate
            | KodoAction::RequestUsbOsUpdate { .. }
            | KodoAction::RequestDeepSleep => self.dispatch_system_action(act),
            KodoAction::SetDayMode(_)
            | KodoAction::DismissFirstBootNotice
            | KodoAction::DismissLifecycleFailure => {}
        }
    }

    fn dispatch_vehicle_action(&mut self, act: KodoAction, clock: FrameClock) {
        match act {
            KodoAction::SetAudioEq { param, value } => {
                self.vehicle_echo_guard.on_local_eq(
                    &mut self.vehicle_state,
                    param,
                    value,
                    Instant::now(),
                );
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetEq { param, value },
                );
            }
            KodoAction::SetVehicleSetting { key, value } => {
                let v = match value {
                    KodoSettingValue::Bool(b) => VehicleSettingValue::Bool(b),
                    KodoSettingValue::Int(i) => VehicleSettingValue::Int(i),
                };
                if let Some(cmd_id) = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetVehicleSetting {
                        key_id: key,
                        key: key.as_str().to_string(),
                        value: v,
                    },
                ) {
                    self.vehicle_echo_guard.on_local_bcm_tracked(
                        &mut self.vehicle_state,
                        cmd_id,
                        key,
                        v,
                        Instant::now(),
                    );
                } else {
                    self.engine.handle_input(
                        KodoInput::VehicleCapabilitiesUpdated(self.vehicle_state),
                        clock.elapsed_s,
                    );
                    if !self.motion.rev_hw {
                        self.engine
                            .set_status_notice_for("Mazda HAL unavailable", 3.0);
                    }
                }
            }
            KodoAction::SetHudBrightness { percent } => {
                self.vehicle_echo_guard.on_local_hud_brightness(
                    &mut self.vehicle_state,
                    percent,
                    Instant::now(),
                );
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetHudBrightness { percent },
                );
            }
            KodoAction::MaintenanceAction(action) => {
                let cmd_id = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::MaintenanceAction(action),
                );
                gl_log!(
                    "MZD_MAINT_ACTION_REQ: id={:?} action={} val={} dist={}",
                    cmd_id,
                    action.action,
                    action.value_u8,
                    action.distance_u32
                );
                if let Some(id) = cmd_id {
                    if self.maint_sync.pending_cmds.len() >= 32 {
                        self.maint_sync.pending_cmds.clear();
                    }
                    self.maint_sync.pending_cmds.insert(id, (action, true));
                } else {
                    if action.action == MAINT_ACTION_SET_OIL_MONITOR_MODE {
                        let prev_flexible = action.value_u8 != 2;
                        self.engine.handle_input(
                            KodoInput::OilMonitorModeReverted(prev_flexible),
                            clock.elapsed_s,
                        );
                        let _ = self.storage.set_maintenance_schedules(
                            self.engine.vehicle_telemetry().maint_schedules,
                        );
                    }
                    if !self.motion.rev_hw {
                        self.engine
                            .set_status_notice_for("Mazda HAL unavailable", 3.0);
                    }
                }
            }
            KodoAction::MaintenanceSchedulesUpdated(sched) => {
                let _ = self.storage.set_maintenance_schedules(sched);
                self.sync_maint_cluster();
            }
            _ => {}
        }
    }

    fn dispatch_system_action(&mut self, act: KodoAction) {
        match act {
            KodoAction::RequestRebootToStock => {
                if let Err(e) =
                    flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage)
                {
                    gl_warn!("MZD_REBOOT_STOCK_STORAGE_FLUSH_ERR: {e}");
                }
                self.hal.pending_reboot_stock_cmd_id = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::RebootStock,
                );
                gl_log!(
                    "MZD_REBOOT_STOCK_REQ: id={:?} live_usb_try={}",
                    self.hal.pending_reboot_stock_cmd_id,
                    self.engine.system_lifecycle().live_usb_try
                );
                if self.hal.pending_reboot_stock_cmd_id.is_none() && !self.motion.rev_hw {
                    self.engine
                        .set_status_notice_for("Mazda HAL unavailable", 3.0);
                }
            }
            KodoAction::RequestEnterBootMenu => {
                if let Err(e) =
                    flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage)
                {
                    gl_warn!("MZD_ENTER_BOOT_MENU_STORAGE_FLUSH_ERR: {e}");
                }
                self.hal.pending_boot_menu_cmd_id = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::EnterBootMenu,
                );
                gl_log!(
                    "MZD_ENTER_BOOT_MENU_REQ: id={:?}",
                    self.hal.pending_boot_menu_cmd_id
                );
                if self.hal.pending_boot_menu_cmd_id.is_none() && !self.motion.rev_hw {
                    self.engine
                        .set_status_notice_for("Mazda HAL unavailable", 3.0);
                }
            }
            KodoAction::RequestUsbUpdate => {
                if let Err(e) =
                    flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage)
                {
                    gl_warn!("MZD_USB_UPDATE_STORAGE_FLUSH_ERR: {e}");
                }
                self.hal.pending_usb_update_cmd_id = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::UsbUpdate {
                        mode: UsbUpdateMode::Install,
                    },
                );
            }
            KodoAction::RequestUsbOsUpdate { mode } => {
                if let Err(e) =
                    flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage)
                {
                    gl_warn!("MZD_USB_OS_UPDATE_STORAGE_FLUSH_ERR: {e}");
                }
                self.hal.pending_usb_update_cmd_id = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::UsbUpdate { mode },
                );
                if self.hal.pending_usb_update_cmd_id.is_none() && !self.motion.rev_hw {
                    self.engine
                        .set_status_notice_for("Mazda HAL unavailable", 3.0);
                }
            }
            KodoAction::RequestDeepSleep if !self.engine.frame().awake && !self.motion.rev_hw => {
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetScreenOff { off: true },
                );
            }
            _ => {}
        }
    }

    fn flush_post_step_outboxes(&mut self, clock: FrameClock) {
        let ef_vol = self.engine.frame();
        let hud_hold = ef_vol.vol_phase != VolHudPhase::Hidden;
        let nav_hud_hold = hud_hold
            && (ef_vol.vol_stream == KodoAudioStream::Nav
                || self.engine.latched_vol_stream() == Some(KodoAudioStream::Nav));
        if hud_hold != self.display_cache.last_hud_hold {
            self.display_cache.last_hud_hold = hud_hold;
            let _ = send_hal_cmd_tracked(
                &mut self.mzd,
                &mut self.hal.ack_tracker,
                HalCommand::SetVolumeHudHold { active: hud_hold },
            );
        }
        self.subsys.sync_nav_hud_hold(nav_hud_hold, clock.now_ms);

        if let Some(cmd) = self.backlight_scale.sync_for_frame(
            self.engine.frame(),
            self.motion.rev_hw,
            self.display_cache.last_night,
        ) {
            let _ = send_hal_cmd_tracked(&mut self.mzd, &mut self.hal.ack_tracker, cmd);
        }

        if let Some(ref mut cb) = self.continuity_bridge {
            while let Some(cmd) = self.subsys.outbox_continuity.pop_front() {
                if cb.send_command(clock.now_ms, cmd) {
                    self.subsys.on_continuity_disconnected(
                        clock.now_ms,
                        &mut self.engine,
                        clock.elapsed_s,
                    );
                }
            }
        }
        if let Some(ref mut ap) = self.usb_audio.player {
            for acmd in ap.drain_hal_commands() {
                let _ = send_hal_cmd_tracked(&mut self.mzd, &mut self.hal.ack_tracker, acmd);
            }
        }
        while let Some(cmd) = self.subsys.outbox_hal.pop_front() {
            let _ = send_hal_cmd_tracked(&mut self.mzd, &mut self.hal.ack_tracker, cmd);
        }

        let warn_sig = (
            self.engine.frame().warnings.active_mask,
            matches!(
                self.engine.frame().confirm_active,
                Some(ConfirmKind::CriticalWarning { .. })
            ),
        );
        if warn_sig != self.hal.last_warnings_log_sig {
            self.hal.last_warnings_log_sig = warn_sig;
            gl_log!(
                "MZD_VEHICLE_WARNINGS: active={} mask=0x{:x} critical_modal={}",
                self.engine.frame().warnings.count(),
                warn_sig.0,
                warn_sig.1,
            );
        }
    }

    /// 1 Hz clock, USB library sync, BT cache grace expiry, debounced storage flush, and async
    /// `SyncGuestStorage` acknowledgement trigger.
    pub(super) fn tick_1hz_housekeeping(&mut self, clock: FrameClock) {
        let sec = clock.elapsed_s as u64;
        if sec != self.last_1hz_sec {
            self.last_1hz_sec = sec;
            if self
                .bt
                .boot_cache
                .should_expire_grace(self.boot.boot_t.elapsed(), self.cp_video.last_carplay_live)
            {
                self.bt.devices.clear();
                self.engine.set_paired_devices(&[]);
                let _ = self.storage.clear_cached_paired_devices();
            }
            self.clock_sync.sync_if_needed(clock.now_ms);
            let unix_s = self
                .clock_sync
                .display_unix_secs(clock.now_ms)
                .unwrap_or_else(|| {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0)
                });
            let tz = TimezoneChoice::from_iana(&self.storage.settings().timezone);
            let clk = format_local_clock_and_date(unix_s, tz);
            self.engine.handle_input(
                KodoInput::ClockSync {
                    hour_24: clk.hour_24,
                    minute: clk.minute,
                    date_label: clk.date_label,
                    clock_valid: clk.valid,
                    outside_temp_f: None,
                },
                clock.elapsed_s,
            );
            let utc_day_now = (clk.valid && unix_s > 0).then_some((unix_s / 86_400) as u32);
            if utc_day_now != self.display_cache.last_utc_day {
                self.display_cache.last_utc_day = utc_day_now;
                self.engine.handle_input(
                    KodoInput::UtcDayUpdated(self.display_cache.last_utc_day),
                    clock.elapsed_s,
                );
                if self.display_cache.last_utc_day.is_some() {
                    self.sync_maint_cluster();
                }
            }
            if let Some((usb_st, tracks)) =
                media::cached_usb_kodo_snapshot(&mut self.usb_audio.last_usb_gen)
            {
                self.engine.set_usb_tracks(usb_st, &tracks);
            }
            if let Some(ref mut flusher) = self.async_storage {
                let _ = flusher.enqueue_dirty(&mut self.storage);
            } else if self.storage.is_dirty() {
                match self.storage.flush() {
                    Ok(true) => {
                        let _ = send_hal_cmd_tracked(
                            &mut self.mzd,
                            &mut self.hal.ack_tracker,
                            HalCommand::SyncGuestStorage,
                        );
                    }
                    Ok(false) => {}
                    Err(e) => gl_warn!("GREENLIGHT_GUEST_STORAGE_FLUSH_ERR: {e}"),
                }
            }
            if let Ok(mut st) = self.hw_status.try_lock() {
                st.vpu_coda_ok = self
                    .video_ipc
                    .as_ref()
                    .is_some_and(PacedDmabufClient::is_connected);
                if self.mzd.is_connected() {
                    st.vip_acks = st.vip_acks.saturating_add(1);
                }
            }
        }

        if self
            .async_storage
            .as_mut()
            .is_some_and(AsyncGuestStorageFlusher::take_sync_ready)
        {
            let _ = send_hal_cmd_tracked(
                &mut self.mzd,
                &mut self.hal.ack_tracker,
                HalCommand::SyncGuestStorage,
            );
        }
    }
}
