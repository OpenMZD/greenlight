// SPDX-License-Identifier: GPL-3.0-or-later
//! 60 Hz `KodoEngine::step()` exhaustive semantic action dispatch (`KodoAction` -> `mzdd` /
//! `cprxd` / storage), post-step outbox flushing, and 1 Hz housekeeping (clock, UTC day,
//! USB library, storage flush).

use super::FrameClock;
use super::boot_waterfall::flush_guest_storage_barrier;
use super::bt_actions::BtAction;
use super::ctx::SupervisorCtx;
use super::dev_sync::DevSyncAction;
use super::fm::FmInputs;
use super::input_dispatch::compute_in_live_carplay_state;
use super::settings_maint::{apply_canonical_setting_change, volume_action_to_hal_cmds};
use crate::guest_storage::AsyncGuestStorageFlusher;
use crate::media;
use crate::pairing::{TimezoneChoice, format_local_clock_and_date};
use greenlight_carplay::{CarPlayUiUrl, ContinuityCommand};
use greenlight_kodo::state::{
    AudioSource, AudioStream as KodoAudioStream, KodoAction, KodoInput, KodoMaintenanceSchedules,
    KodoSettingValue, VolHudPhase,
};
use mzd_protocol::{
    AudioEqParam, HalCommand, MAINT_ACTION_SET_OIL_MONITOR_MODE, MaintenanceAction, PowerPhase,
    RadioBand, UsbUpdateMode, VehicleSettingKey, VehicleSettingValue,
};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Inputs for the supervisor-level `HalCommand::EvictWifiSta` safety gate.
#[derive(Clone, Copy)]
pub(super) struct WifiStaEvictGate {
    pub(super) reverse_engaged: bool,
    pub(super) carplay_active: bool,
    pub(super) pairing_active: bool,
    pub(super) sta_sync_or_power_hold_active: bool,
    pub(super) power_phase: PowerPhase,
}

/// True when any Layer-2 Bluetooth pairing or unsolicited SSP prompt is active.
#[inline]
pub(super) const fn is_evict_pairing_active(
    subsys_pairing: bool,
    kodo_pairing: bool,
    has_pending_ssp: bool,
) -> bool {
    subsys_pairing || kodo_pairing || has_pending_ssp
}

/// Fail-closed supervisor gate ensuring `CmdEvictWifiSta` is never dispatched while CarPlay is
/// live, during FMVSS 111 Reverse, during Bluetooth pairing / SSP, or during PowerHold / Home
/// Wi-Fi STA sync / shutdown.
#[inline]
pub(super) const fn can_evict_wifi_sta(gate: WifiStaEvictGate) -> bool {
    !gate.reverse_engaged
        && !gate.carplay_active
        && !gate.pairing_active
        && !gate.sta_sync_or_power_hold_active
        && !matches!(
            gate.power_phase,
            PowerPhase::PowerHold | PowerPhase::Quiescing | PowerPhase::PoweringDown
        )
}

pub(super) fn stop_usb_audio_if_leaving(
    src: AudioSource,
    player: Option<&mut crate::media::UsbAudioPlayer>,
) -> bool {
    if src != AudioSource::Usb
        && let Some(ap) = player
        && ap.is_playing()
    {
        ap.stop();
        true
    } else {
        false
    }
}

enum VehicleAction {
    SetAudioEq {
        param: AudioEqParam,
        value: i8,
    },
    SetVehicleSetting {
        key: VehicleSettingKey,
        value: KodoSettingValue,
    },
    SetHudBrightness {
        percent: u8,
    },
    MaintenanceAction(MaintenanceAction),
    MaintenanceSchedulesUpdated(KodoMaintenanceSchedules),
}

enum SystemAction {
    RebootToStock,
    EnterBootMenu,
    UsbUpdate(UsbUpdateMode),
    DeepSleep,
}

impl SupervisorCtx {
    /// Step 5j: Step 60 Hz Kodo spring physics, dispatch all semantic `KodoAction`s, flush
    /// post-step HUD/backlight/Continuity/HAL outboxes, and return updated `in_live_carplay`.
    pub(super) fn step_kodo_and_flush(
        &mut self,
        dt: f32,
        clock: FrameClock,
        screen_off: bool,
        kodo_actions: &mut Vec<KodoAction>,
    ) -> bool {
        self.engine.step(dt, clock.elapsed_s);
        kodo_actions.clear();
        kodo_actions.extend(self.engine.drain_actions());
        let mut fm_inputs = FmInputs::default();
        for act in kodo_actions.drain(..) {
            self.dispatch_kodo_action(act, clock, &mut fm_inputs);
        }
        self.flush_native_fm(fm_inputs, clock.now_ms);
        let live_bt_devices = (!self.bt.hydrating_from_cache && self.bt.live_devices_authoritative)
            .then_some(self.bt.devices.as_slice());
        self.subsys.tick_cancelled_quiesce_recovery(
            clock.now_ms,
            self.power_sync.is_power_awake(),
            &self.engine,
            live_bt_devices,
        );
        self.flush_post_step_outboxes(clock);

        let carplay_live_post = self.subsys.modes.carplay_connected();
        let in_live_carplay =
            compute_in_live_carplay_state(&self.engine, carplay_live_post, screen_off);
        self.sync_hid_live_now(in_live_carplay);
        in_live_carplay
    }

    pub(super) fn dispatch_setting_change(&mut self, cat_idx: usize, row_idx: usize, value: i32) {
        let (hal_cmd, force_clock) = apply_canonical_setting_change(
            cat_idx,
            row_idx,
            value,
            &mut self.storage,
            &mut self.subsys,
        );
        if let Some(cmd) = hal_cmd {
            let _ = self.hal.send_hal(cmd);
        }
        if force_clock {
            self.last_1hz_sec = u64::MAX;
        }
    }

    fn dispatch_kodo_action(
        &mut self,
        act: KodoAction,
        clock: FrameClock,
        fm_inputs: &mut FmInputs,
    ) {
        if let Some(dev_act) = map_dev_sync_action(act) {
            self.dispatch_dev_sync_action(dev_act, clock);
            return;
        }
        match act {
            KodoAction::FocusCarPlay { deep_link_maps } => {
                self.subsys.focus_carplay(
                    deep_link_maps.then_some(CarPlayUiUrl::Maps),
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
            }
            KodoAction::ReturnFromCarPlay => {
                self.subsys
                    .return_from_carplay(clock.now_ms, &mut self.engine, clock.elapsed_s);
            }
            KodoAction::SetFmFrequencyKhz(freq_khz) if self.live_fm() => {
                fm_inputs.frequency = Some(freq_khz);
            }
            KodoAction::SetFmFrequencyKhz(freq_khz) => {
                if self.fm_tuner_available() {
                    let _ = self.hal.send_hal(HalCommand::TuneRadio {
                        band: RadioBand::Fm,
                        freq_khz,
                    });
                } else {
                    self.show_fm_disabled_notice();
                }
            }
            KodoAction::SetAudioSource(src) => {
                fm_inputs.selection = Some(src);
                let _ = stop_usb_audio_if_leaving(src, self.usb_audio.player.as_mut());
            }
            KodoAction::UsbSetPlaying(play) => {
                if let Some(ref mut ap) = self.usb_audio.player {
                    if play {
                        ap.play_index(self.engine.frame().audio.usb_idx);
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
                let _ = self.hal.send_hal(vol_cmd);
                if let Some(mc) = mute_cmd {
                    let _ = self.hal.send_hal(mc);
                }
            }
            KodoAction::SetNightTrim(step) => {
                let clamped = step.clamp(-5, 5);
                self.storage.settings_mut().night_trim_step = clamped;
                let _ = self
                    .hal
                    .send_hal(HalCommand::SetNightTrimStep { step: clamped });
            }
            KodoAction::SetCameraMode(mode) => self.select_camera_mode(mode, clock.now),
            KodoAction::SettingChanged {
                cat_idx,
                row_idx,
                value,
            } => self.dispatch_setting_change(cat_idx, row_idx, value),
            KodoAction::RetryCarPlay => {
                self.bt.pairing.on_retry_carplay();
                self.subsys
                    .push_continuity(ContinuityCommand::RequestKeyframe);
            }
            KodoAction::StartBtPairing => self.dispatch_bt_action(BtAction::StartPairing, clock),
            KodoAction::CancelBtPairing { expired } => {
                self.dispatch_bt_action(BtAction::CancelPairing { expired }, clock);
            }
            KodoAction::ConnectPairedDevice(idx) => {
                self.dispatch_bt_action(BtAction::ConnectDevice(idx), clock);
            }
            KodoAction::DisconnectPairedDevice { index, name } => {
                self.dispatch_bt_action(BtAction::DisconnectDevice { index, name }, clock);
            }
            KodoAction::CancelBtConnect => self.dispatch_bt_action(BtAction::CancelConnect, clock),
            KodoAction::ForgetPairedDevice { index, name } => {
                self.dispatch_bt_action(BtAction::ForgetDevice { index, name }, clock);
            }
            KodoAction::RespondSspConfirm { accepted } => {
                self.dispatch_bt_action(BtAction::RespondSspConfirm { accepted }, clock);
            }
            KodoAction::RequestClearPairings => self.dispatch_bt_action(BtAction::ClearAll, clock),
            KodoAction::SetAudioEq { param, value } => {
                self.dispatch_vehicle_action(VehicleAction::SetAudioEq { param, value }, clock);
            }
            KodoAction::SetVehicleSetting { key, value } => {
                self.dispatch_vehicle_action(
                    VehicleAction::SetVehicleSetting { key, value },
                    clock,
                );
            }
            KodoAction::SetHudBrightness { percent } => {
                self.dispatch_vehicle_action(VehicleAction::SetHudBrightness { percent }, clock);
            }
            KodoAction::MaintenanceAction(action) => {
                self.dispatch_vehicle_action(VehicleAction::MaintenanceAction(action), clock);
            }
            KodoAction::MaintenanceSchedulesUpdated(sched) => {
                self.dispatch_vehicle_action(
                    VehicleAction::MaintenanceSchedulesUpdated(sched),
                    clock,
                );
            }
            KodoAction::RequestRebootToStock => {
                self.dispatch_system_action(SystemAction::RebootToStock);
            }
            KodoAction::RequestEnterBootMenu => {
                self.dispatch_system_action(SystemAction::EnterBootMenu);
            }
            KodoAction::RequestUsbUpdate => {
                self.dispatch_system_action(SystemAction::UsbUpdate(UsbUpdateMode::Install));
            }
            KodoAction::RequestUsbOsUpdate { mode } => {
                self.dispatch_system_action(SystemAction::UsbUpdate(mode));
            }
            KodoAction::RequestDeepSleep => self.dispatch_system_action(SystemAction::DeepSleep),
            KodoAction::SetDayMode(_)
            | KodoAction::DismissFirstBootNotice
            | KodoAction::DismissLifecycleFailure
            | KodoAction::SetDeveloperMode { .. }
            | KodoAction::SetAutoDownloadUpdates { .. }
            | KodoAction::SetDevAutoUploadLogs { .. }
            | KodoAction::StartDevWifiSetup
            | KodoAction::StopDevWifiSetup
            | KodoAction::TriggerDevUploadNow
            | KodoAction::SetDevLiveSshDebug { .. }
            | KodoAction::OpenDevSshAuthWindow { .. }
            | KodoAction::RespondDevSshAuth { .. }
            | KodoAction::ForgetDevHomeWifi => {}
        }
    }

    fn dispatch_vehicle_action(&mut self, act: VehicleAction, clock: FrameClock) {
        match act {
            VehicleAction::SetAudioEq { param, value } => {
                self.vehicle_echo_guard.on_local_eq(
                    &mut self.vehicle_state,
                    param,
                    value,
                    Instant::now(),
                );
                let _ = self.hal.send_hal(HalCommand::SetEq { param, value });
            }
            VehicleAction::SetVehicleSetting { key, value } => {
                let v = match value {
                    KodoSettingValue::Bool(b) => VehicleSettingValue::Bool(b),
                    KodoSettingValue::Int(i) => VehicleSettingValue::Int(i),
                };
                if let Some(cmd_id) = self.hal.send_hal(HalCommand::SetVehicleSetting {
                    key_id: key,
                    key: key.as_str().to_string(),
                    value: v,
                }) {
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
                    if !self.is_reverse_engaged() {
                        self.engine
                            .set_status_notice_for("Mazda HAL unavailable", 3.0);
                    }
                }
            }
            VehicleAction::SetHudBrightness { percent } => {
                self.vehicle_echo_guard.on_local_hud_brightness(
                    &mut self.vehicle_state,
                    percent,
                    Instant::now(),
                );
                let _ = self.hal.send_hal(HalCommand::SetHudBrightness { percent });
            }
            VehicleAction::MaintenanceAction(action) => {
                let cmd_id = self.hal.send_hal(HalCommand::MaintenanceAction(action));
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
                    if !self.is_reverse_engaged() {
                        self.engine
                            .set_status_notice_for("Mazda HAL unavailable", 3.0);
                    }
                }
            }
            VehicleAction::MaintenanceSchedulesUpdated(sched) => {
                let _ = self.storage.set_maintenance_schedules(sched);
                self.sync_maint_cluster();
            }
        }
    }

    fn dispatch_system_action(&mut self, act: SystemAction) {
        match act {
            SystemAction::RebootToStock => {
                if let Err(e) =
                    flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage)
                {
                    gl_warn!("MZD_REBOOT_STOCK_STORAGE_FLUSH_ERR: {e}");
                }
                let id = self.hal.send_reboot_stock();
                gl_log!(
                    "MZD_REBOOT_STOCK_REQ: id={:?} live_usb_try={}",
                    id,
                    self.engine.system_lifecycle().live_usb_try
                );
                if id.is_none() && !self.is_reverse_engaged() {
                    self.engine
                        .set_status_notice_for("Mazda HAL unavailable", 3.0);
                }
            }
            SystemAction::EnterBootMenu => {
                if let Err(e) =
                    flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage)
                {
                    gl_warn!("MZD_ENTER_BOOT_MENU_STORAGE_FLUSH_ERR: {e}");
                }
                let id = self.hal.send_boot_menu();
                gl_log!("MZD_ENTER_BOOT_MENU_REQ: id={:?}", id);
                if id.is_none() && !self.is_reverse_engaged() {
                    self.engine
                        .set_status_notice_for("Mazda HAL unavailable", 3.0);
                }
            }
            SystemAction::UsbUpdate(mode) => {
                if let Err(e) =
                    flush_guest_storage_barrier(&mut self.async_storage, &mut self.storage)
                {
                    gl_warn!("MZD_USB_UPDATE_STORAGE_FLUSH_ERR: {e}");
                }
                let id = self.hal.send_usb_update(mode);
                if id.is_none() && !self.is_reverse_engaged() {
                    self.engine
                        .set_status_notice_for("Mazda HAL unavailable", 3.0);
                }
            }
            SystemAction::DeepSleep => {
                if !self.engine.frame().awake && !self.is_reverse_engaged() {
                    let _ = self.hal.send_hal(HalCommand::SetScreenOff { off: true });
                }
            }
        }
    }

    pub(super) fn can_evict_wifi_sta(&self) -> bool {
        can_evict_wifi_sta(WifiStaEvictGate {
            reverse_engaged: self.is_reverse_engaged(),
            carplay_active: self.subsys.modes.carplay_connected() || self.video.is_carplay_live(),
            pairing_active: is_evict_pairing_active(
                self.subsys.is_bt_pairing_active(),
                self.engine.frame().pairing.session.is_active(),
                self.bt.pending_ssp_addr.is_some(),
            ),
            sta_sync_or_power_hold_active: self.dev_sync.is_sta_sync_or_power_hold_active(),
            power_phase: self.motion.last_power_phase,
        })
    }

    fn flush_post_step_outboxes(&mut self, clock: FrameClock) {
        let ef_vol = self.engine.frame();
        let hud_hold = ef_vol.volume.phase != VolHudPhase::Hidden;
        let nav_hud_hold = hud_hold
            && (ef_vol.volume.stream == KodoAudioStream::Nav
                || self.engine.latched_vol_stream() == Some(KodoAudioStream::Nav));
        if hud_hold != self.display_cache.last_hud_hold {
            self.display_cache.last_hud_hold = hud_hold;
            let _ = self
                .hal
                .send_hal(HalCommand::SetVolumeHudHold { active: hud_hold });
        }
        self.subsys.sync_nav_hud_hold(nav_hud_hold, clock.now_ms);

        let rev_hw = self.is_reverse_engaged();
        if let Some(cmd) = self
            .backlight_scale
            .sync_for_frame(self.engine.frame(), rev_hw)
        {
            let _ = self.hal.send_hal(cmd);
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
        let live_fm = self.live_fm();
        if let Some(ref mut ap) = self.usb_audio.player {
            for acmd in ap.drain_hal_commands() {
                let _ = self.hal.send_hal(acmd);
            }
        }
        while let Some(cmd) = self.subsys.outbox_hal.pop_front() {
            if let HalCommand::SeekRadio { up } = cmd {
                if live_fm {
                    if self.fm_tuner_available() {
                        self.native_fm.seek(up, &mut self.engine);
                    }
                    continue;
                }
                if !self.fm_tuner_available() {
                    continue;
                }
            }
            if matches!(cmd, HalCommand::EvictWifiSta { .. }) && !self.can_evict_wifi_sta() {
                gl_log!(
                    "WIFI_STA_EVICT_SUPPRESSED: rev={} cp_conn={} cp_vid={} pairing={} sta_sync={} phase={:?}",
                    rev_hw,
                    self.subsys.modes.carplay_connected(),
                    self.video.is_carplay_live(),
                    is_evict_pairing_active(
                        self.subsys.is_bt_pairing_active(),
                        self.engine.frame().pairing.session.is_active(),
                        self.bt.pending_ssp_addr.is_some(),
                    ),
                    self.dev_sync.is_sta_sync_or_power_hold_active(),
                    self.motion.last_power_phase,
                );
                continue;
            }
            if rev_hw && matches!(cmd, HalCommand::SetHudNav { .. }) {
                self.subsys.defer_hud_nav_while_reverse(cmd);
                continue;
            }
            let _ = self.hal.send_hal(cmd);
        }
        self.hal.log_warnings_if_changed(&self.engine);
    }

    /// 1 Hz clock, UTC day, USB library sync, debounced storage flush, and async
    /// `SyncGuestStorage` acknowledgement trigger.
    pub(super) fn tick_1hz_housekeeping(&mut self, clock: FrameClock) {
        let sec = clock.elapsed_s as u64;
        if sec != self.last_1hz_sec {
            self.last_1hz_sec = sec;
            self.expire_camera_request(clock.now);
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
                        let _ = self.hal.send_hal(HalCommand::SyncGuestStorage);
                    }
                    Ok(false) => {}
                    Err(e) => gl_warn!("GREENLIGHT_GUEST_STORAGE_FLUSH_ERR: {e}"),
                }
            }
        }

        if self
            .async_storage
            .as_mut()
            .is_some_and(AsyncGuestStorageFlusher::take_sync_ready)
        {
            let _ = self.hal.send_hal(HalCommand::SyncGuestStorage);
        }
    }
}

fn map_dev_sync_action(act: KodoAction) -> Option<DevSyncAction> {
    match act {
        KodoAction::SetDeveloperMode { enabled } => {
            Some(DevSyncAction::SetDeveloperMode { enabled })
        }
        KodoAction::SetAutoDownloadUpdates { enabled } => {
            Some(DevSyncAction::SetAutoDownloadUpdates { enabled })
        }
        KodoAction::SetDevAutoUploadLogs { enabled } => {
            Some(DevSyncAction::SetDevAutoUploadLogs { enabled })
        }
        KodoAction::StartDevWifiSetup => Some(DevSyncAction::StartDevWifiSetup),
        KodoAction::StopDevWifiSetup => Some(DevSyncAction::StopDevWifiSetup),
        KodoAction::TriggerDevUploadNow => Some(DevSyncAction::TriggerDevUploadNow),
        KodoAction::SetDevLiveSshDebug { enabled } => {
            Some(DevSyncAction::SetDevLiveSshDebug { enabled })
        }
        KodoAction::OpenDevSshAuthWindow { duration_secs } => {
            Some(DevSyncAction::OpenDevSshAuthWindow { duration_secs })
        }
        KodoAction::RespondDevSshAuth {
            request_id,
            decision,
        } => Some(DevSyncAction::RespondDevSshAuth {
            request_id,
            decision,
        }),
        KodoAction::ForgetDevHomeWifi => Some(DevSyncAction::ForgetDevHomeWifi),
        _ => None,
    }
}
