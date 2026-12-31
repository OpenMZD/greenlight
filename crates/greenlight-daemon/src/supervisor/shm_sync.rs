// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-1 `/run/mzd/state.shm` 60 Hz seqlock polling, DRM master failover reclaim, FMVSS 111
//! Reverse level/edge synchronization, Continuity IPC polling, and shared power-wake helpers.

use super::FrameClock;
use super::ctx::SupervisorCtx;
use super::power::{PowerWakeInput, apply_power_wake_sleep, hal_audio_output_ready_from_snapshot};
use super::settings_maint::maybe_sync_maint_cluster_plan;
use crate::clock_sync::PhoneTimeUpdate;
use crate::subsystems::GuestSubsystems;
use crate::subsystems::unix_ipc::ContinuityPollResult;
use greenlight_carplay::ContinuityEvent;
use greenlight_kodo::state::{KodoEngine, KodoInput};
use mzd_protocol::{HalCommand, MzdFlags, PowerPhase, StateSnapshot};
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

/// Apply one [`crate::subsystems::unix_ipc::ContinuityIpcBridge::poll_events`] tick in strict
/// chronological socket order:
///
/// 1. `poll.connected` (`on_continuity_connected`)
/// 2. every buffered [`ContinuityEvent`] read before EOF (`cont_batch.drain(..)`)
/// 3. `poll.unix_disconnected` (local video teardown + `on_continuity_disconnected`)
///
/// Draining `cont_batch` strictly before `on_continuity_disconnected` ensures a dying `cprxd`'s
/// final `SessionState { connected: false, session_id }` sent immediately before socket EOF within
/// the same 60 Hz tick cannot run after `on_continuity_disconnected` and re-populate
/// `latest_seen_session_id` (which would drop a respawned `cprxd`'s fresh `session_id = 1` as
/// `CARPLAY_SESSION_STALE_IGNORED`).
pub(super) fn apply_continuity_poll_batch(
    poll: ContinuityPollResult,
    cont_batch: &mut Vec<ContinuityEvent>,
    clock: FrameClock,
    subsys: &mut GuestSubsystems,
    engine: &mut KodoEngine,
    on_unix_disconnected: impl FnOnce(&mut KodoEngine),
) {
    if poll.connected {
        subsys.on_continuity_connected(clock.now_ms, engine, clock.elapsed_s);
    }
    for cev in cont_batch.drain(..) {
        subsys.on_continuity_event(cev, clock.now_ms, engine, clock.elapsed_s);
    }
    if poll.unix_disconnected {
        on_unix_disconnected(engine);
        subsys.on_continuity_disconnected(clock.now_ms, engine, clock.elapsed_s);
    }
}

/// Refresh the per-tick `StateSnapshot` whenever DRM master reclaim ran (`Ok(true)`), since
/// `claim_drm_master()` may block up to 250 ms and reconcile Reverse against a fresher post-claim
/// snapshot before returning.
pub(super) fn resolve_tick_snapshot_after_reclaim<C>(
    ctx: &mut C,
    initial: StateSnapshot,
    reclaim_fn: impl FnOnce(&mut C, &StateSnapshot) -> Result<bool, String>,
    read_fresh: impl FnOnce(&mut C) -> StateSnapshot,
) -> Result<StateSnapshot, String> {
    if reclaim_fn(ctx, &initial)? {
        Ok(read_fresh(ctx))
    } else {
        Ok(initial)
    }
}

impl SupervisorCtx {
    pub(super) fn sync_maint_cluster(&mut self) {
        let motion = self.motion_gate();
        let (mzd, ack_tracker) = self.hal.parts_mut();
        maybe_sync_maint_cluster_plan(mzd, ack_tracker, &self.engine, motion, &mut self.maint_sync);
    }

    /// Step 5a: 150 ms-paced auto-reconnect for `mzdd` & L1-bound DMABUF producers.
    pub(super) fn reconnect_channels(&mut self) {
        self.hal.maybe_reconnect_and_heartbeat();
        self.video.reconnect_ipc();
    }

    /// Step 5b: `< 50 ns` zero-syscall `state.shm` seqlock read, DRM master reclaim after yield,
    /// FMVSS 111 Reverse edge/desync synchronization, and SHM telemetry mirror.
    pub(super) fn poll_shm_and_drm_reclaim(
        &mut self,
        clock: FrameClock,
    ) -> Result<StateSnapshot, String> {
        let initial = self.hal.read_state();
        if initial.max_volume > 0 {
            self.display_cache.last_max_vol = initial.max_volume;
        }
        let snap = resolve_tick_snapshot_after_reclaim(
            self,
            initial,
            |ctx, s| ctx.reclaim_drm_master_if_ready(s, clock),
            |ctx| ctx.hal.read_state(),
        )?;
        if snap.max_volume > 0 {
            self.display_cache.last_max_vol = snap.max_volume;
        }
        self.sync_reverse_from_snapshot(&snap, clock);
        self.sync_shm_fields(&snap, clock);
        Ok(snap)
    }

    /// Step 5d: Poll deferred OEM icon loader & CarPlay Continuity Unix client IPC
    /// (`/run/cprxd/control.sock`) plus phone wall-clock updates.
    pub(super) fn poll_continuity_and_icons(
        &mut self,
        clock: FrameClock,
        cont_batch: &mut Vec<ContinuityEvent>,
    ) {
        if let Some(ref rx) = self.oem_icons_rx {
            match rx.try_recv() {
                Ok(icons) => {
                    self.subsys.set_oem_icons(icons);
                    self.oem_icons_rx = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.subsys.set_oem_icons(None);
                    self.oem_icons_rx = None;
                }
            }
        }
        cont_batch.clear();
        let cont_poll = if let Some(ref mut cb) = self.continuity_bridge {
            cb.poll_events(cont_batch, 32)
        } else {
            ContinuityPollResult::default()
        };
        let video = &mut self.video;
        let run_dir = self.hal.run_dir();
        let waterfall = &self.waterfall;
        let ui_rec = &self.ui_rec;
        apply_continuity_poll_batch(
            cont_poll,
            cont_batch,
            clock,
            &mut self.subsys,
            &mut self.engine,
            |engine| {
                if video.is_carplay_live() {
                    video.teardown_carplay_video(
                        engine,
                        run_dir,
                        waterfall,
                        ui_rec,
                        clock.elapsed_s,
                    );
                }
            },
        );
        let mut phone_time_changed = false;
        for pt in self.subsys.drain_phone_time_updates() {
            phone_time_changed = true;
            match pt {
                PhoneTimeUpdate::Observation(obs) => {
                    self.clock_sync.on_phone_time_observation(obs, clock.now_ms);
                }
                PhoneTimeUpdate::Disconnected => {
                    self.clock_sync.on_phone_disconnected(clock.now_ms);
                }
            }
        }
        if phone_time_changed {
            self.clock_sync.sync_if_needed(clock.now_ms);
        }
    }

    fn reclaim_drm_master_if_ready(
        &mut self,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) -> Result<bool, String> {
        if !self.video.poll_ready_to_reclaim(snap, clock.now) {
            return Ok(false);
        }
        if !(self.hal.claim_drm_master(Duration::from_millis(250))
            || !self.hal.read_state().is_drm_failover())
        {
            return Ok(false);
        }
        let post_snap = self.hal.read_state();
        let rev_after =
            (post_snap.is_valid_header() && post_snap.is_reverse()) || self.motion.rev_override;
        // Reconcile Reverse state BEFORE reclaiming/reopening GLES2 so an initial reopen swap
        // paints the exact post-yield screen (never flashing 1 stale Reverse frame when Reverse
        // disengaged, and snapping straight into Reverse with live camera lock state when true).
        if rev_after {
            self.video
                .prepare_reverse_for_reclaim(&mut self.engine, &post_snap);
        }
        self.subsys
            .sync_reverse_state(rev_after, clock.now_ms, &mut self.engine, clock.elapsed_s);
        if let Some(ref mut rt) = self.map_rt {
            rt.set_reverse_engaged(rev_after);
        }
        if rev_after {
            self.sync_hid_live_now(false);
        }
        let (reclaimed_in_place, caps) = self
            .video
            .reclaim_or_reopen_drm(&mut self.engine, rev_after)?;
        let _ = self.hal.send_hal(HalCommand::GuestReady { caps });
        gl_log!(
            "MZD_DRM_MASTER_RECLAIMED_AFTER_YIELD: caps=0x{caps:x} in_place={reclaimed_in_place}"
        );
        Ok(true)
    }

    fn sync_reverse_from_snapshot(&mut self, snap: &StateSnapshot, clock: FrameClock) {
        let override_changed = self.motion.rev_override != self.motion.last_rev_override;
        self.motion.last_rev_override = self.motion.rev_override;
        let eff_rev = if snap.is_valid_header() {
            snap.is_reverse() || self.motion.rev_override
        } else if override_changed {
            self.motion.rev_override
        } else {
            return;
        };
        if eff_rev == self.is_reverse_engaged() {
            return;
        }
        if let Some(ref mut rt) = self.map_rt {
            rt.set_reverse_engaged(eff_rev);
        }
        self.subsys
            .sync_reverse_state(eff_rev, clock.now_ms, &mut self.engine, clock.elapsed_s);
        if eff_rev {
            self.sync_hid_live_now(false);
        }
    }

    fn sync_shm_fields(&mut self, snap: &StateSnapshot, clock: FrameClock) {
        if !snap.is_valid_header() {
            return;
        }
        if snap.is_night_mode() != self.display_cache.last_night {
            self.display_cache.last_night = snap.is_night_mode();
            self.engine.handle_input(
                KodoInput::IlluminationChanged {
                    day_mode: !self.display_cache.last_night,
                },
                clock.elapsed_s,
            );
            self.subsys
                .on_night_mode_changed(self.display_cache.last_night);
        }
        if snap.scrim_alpha != self.display_cache.last_scrim {
            self.display_cache.last_scrim = snap.scrim_alpha;
            self.engine.handle_input(
                KodoInput::SetNightScrim(f32::from(self.display_cache.last_scrim) / 255.0),
                clock.elapsed_s,
            );
        }
        self.apply_screen_off_observation((snap.flags & MzdFlags::SCREEN_OFF) != 0, snap, clock);
        if snap.steering_deg_x10 != self.motion.last_steer_x10 {
            self.motion.last_steer_x10 = snap.steering_deg_x10;
            self.engine.handle_input(
                KodoInput::SteeringAngleDeg(snap.steering_deg()),
                clock.elapsed_s,
            );
        }
        if snap.speed_kph_x10 != self.motion.last_speed_kph_x10 {
            self.motion.last_speed_kph_x10 = snap.speed_kph_x10;
            self.engine.handle_input(
                KodoInput::VehicleSpeedChanged(self.motion.last_speed_kph_x10),
                clock.elapsed_s,
            );
        }
        let live_usb_try_now = snap.is_live_usb();
        if live_usb_try_now != self.display_cache.last_live_usb_try {
            self.display_cache.last_live_usb_try = live_usb_try_now;
            self.engine
                .set_live_usb_try(self.display_cache.last_live_usb_try);
        }
        if snap.seq != 0 {
            if let Some(hal_audio_ready) = hal_audio_output_ready_from_snapshot(snap) {
                self.subsys.set_hal_audio_output_ready(hal_audio_ready);
            }
            if let Ok(phase) = PowerPhase::try_from(snap.power_phase) {
                self.motion.last_power_phase = phase;
            }
            let snap_batt_mv = snap.battery_mv_opt();
            if snap_batt_mv.is_some() && snap_batt_mv != self.display_cache.last_battery_mv {
                self.display_cache.last_battery_mv = snap_batt_mv;
                self.engine.handle_input(
                    KodoInput::BatteryVoltageUpdated(self.display_cache.last_battery_mv),
                    clock.elapsed_s,
                );
            }
        }
    }

    pub(super) fn apply_screen_off_observation(
        &mut self,
        screen_off: bool,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) {
        let prev_blanked = self.power_sync.is_screen_blanked();
        let woke = self.power_sync.on_screen_off_observed(screen_off, snap);
        if screen_off != prev_blanked {
            self.engine.handle_input(
                KodoInput::ScreenOffChanged { off: screen_off },
                clock.elapsed_s,
            );
        }
        if !woke {
            return;
        }
        self.subsys
            .set_power_awake(self.power_sync.is_power_awake());
        if !self.engine.frame().awake {
            self.apply_wake_sleep_now(true, snap, clock);
        }
    }

    pub(super) fn apply_wake_sleep_now(
        &mut self,
        awake: bool,
        snap: &StateSnapshot,
        clock: FrameClock,
    ) {
        let dmabuf_live = self.video.dmabuf_stream_live();
        apply_power_wake_sleep(
            PowerWakeInput {
                awake,
                rev_hw: self.is_reverse_engaged(),
                dmabuf_live,
                clock,
                snap,
                day_brightness_pct: self.storage.settings().day_brightness_pct,
            },
            &mut self.boot.acc_on_reveal_emitted,
            &self.waterfall,
            &mut self.engine,
            &mut self.subsys,
        );
    }
}
