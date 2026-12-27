// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-1 `/run/mzd/state.shm` 60 Hz seqlock polling, DRM master failover reclaim, FMVSS 111
//! Reverse level/edge synchronization, and shared power-wake / maintenance-cluster helpers.

use super::ctx::SupervisorCtx;
use super::display_backend::DisplayBackend;
use super::power::{PowerWakeInput, apply_power_wake_sleep};
use super::settings_maint::maybe_sync_maint_cluster_plan;
use super::vehicle_echo::send_hal_cmd_tracked;
use super::{FrameClock, screen_label};
use crate::kodo_host::PacedDmabufClient;
use greenlight_kodo::state::{KodoInput, Screen};
use mzd_dmabuf_egl::resolve_camera_sock_path;
use mzd_protocol::{HalCommand, MzdFlags, StateSnapshot};
use std::time::Duration;

impl SupervisorCtx {
    pub(super) fn sync_maint_cluster(&mut self) {
        let motion = self.motion_gate();
        maybe_sync_maint_cluster_plan(
            &mut self.mzd,
            &mut self.hal.ack_tracker,
            &self.engine,
            motion,
            &mut self.maint_sync,
        );
    }

    /// Step 5a: 150 ms-paced auto-reconnect for `mzdd` & L1-bound DMABUF producers.
    pub(super) fn reconnect_channels(&mut self) {
        self.mzd.maybe_reconnect();
        self.mzd.tick_heartbeat();
        if let Some(ref mut vipc) = self.video_ipc {
            vipc.maybe_reconnect();
        }
        if let Some(ref mut cipc) = self.camera_ipc {
            cipc.maybe_reconnect();
        }
    }

    /// Step 5b: `< 50 ns` zero-syscall `state.shm` seqlock read, DRM master reclaim after yield,
    /// FMVSS 111 Reverse edge/desync synchronization, and SHM telemetry mirror.
    pub(super) fn poll_shm_and_drm_reclaim(&mut self, clock: FrameClock) -> StateSnapshot {
        let snap = self.mzd.read_state();
        if snap.max_volume > 0 {
            self.display_cache.last_max_vol = snap.max_volume;
        }
        self.reclaim_drm_master_if_ready(&snap, clock);
        self.sync_reverse_from_snapshot(&snap, clock);
        self.sync_shm_fields(&snap, clock);
        snap
    }

    fn reclaim_drm_master_if_ready(&mut self, snap: &StateSnapshot, clock: FrameClock) {
        if !self.drm_yield.poll_ready_to_reclaim(snap, clock.now) {
            return;
        }
        if !(self.mzd.claim_drm_master(Duration::from_millis(250))
            || !self.mzd.read_state().is_drm_failover())
        {
            return;
        }
        let post_snap = self.mzd.read_state();
        let rev_after = post_snap.is_reverse() || self.motion.rev_override;
        if rev_after {
            let locked_now = post_snap.camera_sig_state == 2
                || self.cam_video.last_cam_ipc_sig == Some(2)
                || self.cam_video.last_cam_signal.is_some_and(|(l, _)| l);
            let warming_now = !locked_now;
            self.engine.enter_cold_reverse_boot(locked_now, warming_now);
            self.cam_video.last_cam_signal = Some((locked_now, warming_now));
        }
        self.subsys
            .sync_reverse_state(rev_after, clock.now_ms, &mut self.engine, clock.elapsed_s);
        self.motion.rev_hw = rev_after;
        let reclaimed_in_place = self
            .backend
            .as_mut()
            .is_some_and(|b| b.reclaim_master().is_ok());
        if !reclaimed_in_place {
            let reopened = DisplayBackend::open(&mut self.engine, rev_after, false);
            if reopened.is_kodo_gles() && self.camera_ipc.is_none() {
                self.camera_ipc = Some(PacedDmabufClient::new(resolve_camera_sock_path()));
            }
            self.backend = Some(reopened);
        }
        let caps = self
            .backend
            .as_ref()
            .map_or(0, DisplayBackend::guest_ready_caps);
        self.drm_yield.mark_reclaimed();
        let _ = send_hal_cmd_tracked(
            &mut self.mzd,
            &mut self.hal.ack_tracker,
            HalCommand::GuestReady { caps },
        );
        gl_log!(
            "MZD_DRM_MASTER_RECLAIMED_AFTER_YIELD: caps=0x{caps:x} in_place={reclaimed_in_place}"
        );
    }

    fn sync_reverse_from_snapshot(&mut self, snap: &StateSnapshot, clock: FrameClock) {
        let eff_rev = snap.is_reverse() || self.motion.rev_override;
        let rev_edge = eff_rev != self.motion.rev_hw;
        let rev_desync = if eff_rev {
            !self.subsys.is_reverse_active()
                || !self.engine.hw_reverse_engaged()
                || self.engine.frame().screen != Screen::Reverse
        } else {
            self.subsys.is_reverse_active() || self.engine.hw_reverse_engaged()
        };
        if !(rev_edge || rev_desync) {
            return;
        }
        if rev_desync && !rev_edge {
            gl_warn!(
                "REVERSE_STATE_RESYNC: hw={eff_rev} subsys={} eng_hw={} screen={}",
                self.subsys.is_reverse_active(),
                self.engine.hw_reverse_engaged(),
                screen_label(self.engine.frame().screen),
            );
        }
        self.motion.rev_hw = eff_rev;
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
        if !self.power_sync.on_screen_off_observed(screen_off, snap) {
            return;
        }
        self.subsys
            .set_audio_output_ready(self.power_sync.is_power_awake());
        if self.power_sync.is_power_awake() {
            self.subsys
                .maybe_recover_carplay_after_cancelled_quiesce(self.engine.frame().pairing_active);
        }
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
        let dmabuf_live = self
            .backend
            .as_ref()
            .is_some_and(DisplayBackend::dmabuf_stream_live);
        apply_power_wake_sleep(
            PowerWakeInput {
                awake,
                rev_hw: self.motion.rev_hw,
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
