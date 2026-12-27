// SPDX-License-Identifier: GPL-3.0-or-later
//! Local UDP bench/HIL `glctl` event dispatch (`127.0.0.1:49875`) and `UiEvent::SetView` handling.

use super::FrameClock;
use super::bt_pairing::connected_bt_mac;
use super::ctx::SupervisorCtx;
use super::input_dispatch::{
    compute_in_live_carplay_state, forward_carplay_key, forward_carplay_rotary,
};
use super::vehicle_echo::send_hal_cmd_tracked;
use crate::carplay_hid::CarPlayHidState;
use crate::input::UiEvent;
use crate::kodo_host::{apply_daemon_view_to_kodo, apply_radio_mode_to_kodo};
use crate::pairing::TimezoneChoice;
use crate::subsystems::GuestSubsystems;
use greenlight_compositor::ui::ActiveView;
use greenlight_kodo::state::{
    CARPLAY_ROW_COMMANDER_HOME, CAT_CARPLAY, CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF,
    DISPLAY_ROW_ILLUMINATION, DISPLAY_ROW_TIMEZONE, DISPLAY_ROW_WAKE_FOR_NAV, KodoEngine,
    KodoInput, MapOrientation, Screen, TouchEventKind,
};
use greenlight_maps::{GeoCoord, GpsFix};
use mzd_protocol::HalCommand;

/// Apply a `UiEvent::SetView` request while preserving lazy `Take Screen` post-IDR reveal gating
/// when switching onto CarPlay after `Take(Accessory)` (and respecting FMVSS 111 hardware Reverse).
pub(super) fn apply_ui_set_view(
    view: ActiveView,
    rev_hw: bool,
    clock: FrameClock,
    engine: &mut KodoEngine,
    subsys: &mut GuestSubsystems,
) {
    if matches!(view, ActiveView::CarPlay)
        && !rev_hw
        && engine.frame().screen != Screen::CarPlay
        && engine.frame().screen != Screen::Reverse
        && (subsys.is_screen_taken_by_accessory() || subsys.is_awaiting_post_idr_reveal())
    {
        subsys.focus_carplay(false, clock.now_ms, engine, clock.elapsed_s);
    } else {
        apply_daemon_view_to_kodo(engine, view, clock.elapsed_s);
        subsys.sync_local_screen_owner(
            engine.frame().screen,
            clock.now_ms,
            engine,
            clock.elapsed_s,
        );
    }
}

impl SupervisorCtx {
    pub(super) fn drain_udp_events(
        &mut self,
        clock: FrameClock,
        screen_off: bool,
        in_live_carplay: &mut bool,
    ) {
        self.input.udp_batch.clear();
        if let Ok(mut q) = self.input.udp_events.lock() {
            while let Some(ev) = q.pop_front() {
                self.input.udp_batch.push(ev);
            }
        }
        let mut events = std::mem::take(&mut self.input.udp_batch);
        for uev in events.drain(..) {
            self.dispatch_udp_event(uev, clock, screen_off, in_live_carplay);
        }
        self.input.udp_batch = events;
    }

    fn refresh_live_carplay_hid(&mut self, screen_off: bool, in_live_carplay: &mut bool) {
        *in_live_carplay = compute_in_live_carplay_state(
            &self.engine,
            self.motion.rev_hw,
            self.cp_video.last_carplay_live,
            screen_off,
        );
        self.sync_hid_live_now(*in_live_carplay);
    }

    fn dispatch_udp_event(
        &mut self,
        uev: UiEvent,
        clock: FrameClock,
        screen_off: bool,
        in_live_carplay: &mut bool,
    ) {
        match uev {
            UiEvent::Knob(_)
            | UiEvent::Volume(_)
            | UiEvent::Key { .. }
            | UiEvent::Touch { .. }
            | UiEvent::SetView(_)
            | UiEvent::SetRadioMode(_) => {
                self.dispatch_udp_hid_and_view(uev, clock, screen_off, in_live_carplay);
            }
            UiEvent::SetBrightnessPct(_)
            | UiEvent::SetReverseOverride(_)
            | UiEvent::SetNightOverride(_)
            | UiEvent::SetAutoScreenOff(_)
            | UiEvent::SetWakeForNav(_)
            | UiEvent::SetCommanderMapping { .. }
            | UiEvent::SetTimezone(_)
            | UiEvent::SaveFmPreset { .. }
            | UiEvent::RemoveFmPreset { .. }
            | UiEvent::SetBtPairing(_)
            | UiEvent::ClearPairings => self.dispatch_udp_settings_and_bt(uev, clock),
            UiEvent::MapZoom(_)
            | UiEvent::MapOrientationNorthUp(_)
            | UiEvent::MapRecenter
            | UiEvent::MapGps { .. }
            | UiEvent::MapGpsClear
            | UiEvent::MapLoadPack(_)
            | UiEvent::MapDemo(_) => self.dispatch_udp_map_event(uev, clock),
        }
    }

    fn dispatch_udp_hid_and_view(
        &mut self,
        uev: UiEvent,
        clock: FrameClock,
        screen_off: bool,
        in_live_carplay: &mut bool,
    ) {
        match uev {
            UiEvent::Knob(d) => {
                if *in_live_carplay {
                    forward_carplay_rotary(
                        i32::from(d),
                        &mut self.input.carplay_hid,
                        self.input.input_bridge.as_ref(),
                        &self.input.hid_sender,
                        &self.ui_rec,
                    );
                } else {
                    self.engine
                        .handle_input(KodoInput::CommanderRotate(d), clock.elapsed_s);
                }
            }
            UiEvent::Volume(d) => {
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::AdjustVolume {
                        delta: i32::from(d),
                    },
                );
            }
            UiEvent::Key { key, pressed } => {
                if *in_live_carplay && CarPlayHidState::is_carplay_key(key) {
                    forward_carplay_key(
                        key,
                        pressed,
                        clock.now,
                        &mut self.input.carplay_hid,
                        self.input.input_bridge.as_ref(),
                        &self.input.hid_sender,
                        &self.ui_rec,
                    );
                } else {
                    self.subsys.handle_button(
                        key,
                        pressed,
                        clock.now_ms,
                        &mut self.engine,
                        clock.elapsed_s,
                    );
                    self.drain_directives_now(clock.elapsed_s);
                    self.refresh_live_carplay_hid(screen_off, in_live_carplay);
                }
            }
            UiEvent::Touch { slot, down, x, y } => {
                self.dispatch_udp_touch(slot, down, x, y, clock, screen_off, in_live_carplay);
            }
            UiEvent::SetView(v) => {
                apply_ui_set_view(
                    v,
                    self.motion.rev_hw,
                    clock,
                    &mut self.engine,
                    &mut self.subsys,
                );
                self.refresh_live_carplay_hid(screen_off, in_live_carplay);
            }
            UiEvent::SetRadioMode(on) => {
                if on
                    && let Some(ref mut ap) = self.usb_audio.player
                    && ap.is_playing()
                {
                    ap.stop();
                }
                apply_radio_mode_to_kodo(&mut self.engine, on, clock.elapsed_s);
                self.subsys.sync_local_screen_owner(
                    self.engine.frame().screen,
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
                self.refresh_live_carplay_hid(screen_off, in_live_carplay);
            }
            _ => {}
        }
    }

    fn dispatch_udp_touch(
        &mut self,
        slot: u8,
        down: bool,
        x: u16,
        y: u16,
        clock: FrameClock,
        screen_off: bool,
        in_live_carplay: &mut bool,
    ) {
        if *in_live_carplay {
            if let Some(ref bridge) = self.input.input_bridge {
                bridge.forward_carplay_single_slot(slot, down, x, y, clock.now_ms);
            } else {
                let ev_us = self.input.touch_clock.resolve_us(0, clock.now_ms);
                let mt = self
                    .input
                    .multitouch
                    .process_single_slot(slot, down, x, y, ev_us, true, false);
                if let Some(ref pre) = mt.pre_up_hid {
                    self.input.hid_sender.send(pre);
                }
                if let Some(ref pkt) = mt.primary_hid {
                    self.input.hid_sender.send(pkt);
                }
            }
        } else if slot == 0 {
            let kind = if down {
                if self.input.native_touch_down {
                    TouchEventKind::Move
                } else {
                    TouchEventKind::Down
                }
            } else {
                TouchEventKind::Up
            };
            self.input.native_touch_down = down;
            self.engine.handle_input(
                KodoInput::Touch {
                    kind,
                    x: f32::from(x),
                    y: f32::from(y),
                },
                clock.elapsed_s,
            );
            self.refresh_live_carplay_hid(screen_off, in_live_carplay);
        }
    }

    fn dispatch_udp_settings_and_bt(&mut self, uev: UiEvent, clock: FrameClock) {
        match uev {
            UiEvent::SetBrightnessPct(pct) => {
                self.storage.settings_mut().day_brightness_pct = pct.clamp(5, 100);
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetBrightness { percent: pct },
                );
            }
            UiEvent::SetReverseOverride(on) => self.motion.rev_override = on,
            UiEvent::SetNightOverride(ov) => {
                self.storage.settings_mut().set_night_override(ov);
                self.subsys.set_night_override(ov);
                self.engine.set_setting_cycle_silent(
                    CAT_DISPLAY,
                    DISPLAY_ROW_ILLUMINATION,
                    self.storage.settings().illumination_cycle_idx(),
                );
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetNightMode {
                        mode: self.storage.settings().night_mode_policy(),
                    },
                );
            }
            UiEvent::SetAutoScreenOff(t) => {
                let secs = (t.as_ms().unwrap_or(0) / 1_000) as u16;
                self.storage.settings_mut().screen_off_timeout_secs = secs;
                self.engine.set_setting_cycle_silent(
                    CAT_DISPLAY,
                    DISPLAY_ROW_AUTO_SCREEN_OFF,
                    self.storage.settings().screen_off_cycle_idx(),
                );
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetScreenOffTimeout {
                        seconds: secs,
                        wake_for_nav: Some(self.storage.settings().wake_for_nav),
                    },
                );
            }
            UiEvent::SetWakeForNav(w) => {
                self.storage.settings_mut().wake_for_nav = w;
                self.engine
                    .set_setting_toggle_silent(CAT_DISPLAY, DISPLAY_ROW_WAKE_FOR_NAV, w);
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::SetScreenOffTimeout {
                        seconds: self.storage.settings().screen_off_timeout_secs,
                        wake_for_nav: Some(w),
                    },
                );
            }
            UiEvent::SetCommanderMapping { home, favorites } => {
                self.storage
                    .settings_mut()
                    .set_commander_mapping(home, favorites);
                self.engine.set_setting_cycle_silent(
                    CAT_CARPLAY,
                    CARPLAY_ROW_COMMANDER_HOME,
                    self.storage.settings().commander_home_cycle_idx(),
                );
                let mut cfg = self.subsys.buttons.config();
                cfg.home_mapping = home;
                cfg.favorites_mapping = favorites;
                self.subsys.buttons.set_config(cfg);
            }
            UiEvent::SetTimezone(tz) => {
                let idx = TimezoneChoice::from_iana(&tz) as usize;
                self.storage.settings_mut().timezone = tz;
                self.engine
                    .set_setting_cycle_silent(CAT_DISPLAY, DISPLAY_ROW_TIMEZONE, idx);
                self.last_1hz_sec = u64::MAX;
            }
            UiEvent::SaveFmPreset {
                slot,
                freq_khz,
                label,
            } => {
                let _ = self
                    .storage
                    .settings_mut()
                    .save_fm_preset(slot, freq_khz, label);
            }
            UiEvent::RemoveFmPreset { slot } => {
                let _ = self.storage.settings_mut().remove_fm_preset(slot);
            }
            UiEvent::SetBtPairing(on) => self.handle_udp_bt_pairing(on, clock),
            UiEvent::ClearPairings => {
                let carplay_live = self.cp_video.last_carplay_live;
                if carplay_live {
                    self.teardown_local_carplay_video(clock.elapsed_s);
                }
                self.subsys.on_clear_carplay_pairings(
                    carplay_live,
                    clock.now_ms,
                    &mut self.engine,
                    clock.elapsed_s,
                );
                let _ = send_hal_cmd_tracked(
                    &mut self.mzd,
                    &mut self.hal.ack_tracker,
                    HalCommand::BtClearAll,
                );
            }
            _ => {}
        }
    }

    fn handle_udp_bt_pairing(&mut self, on: bool, clock: FrameClock) {
        if on {
            let carplay_live = self.cp_video.last_carplay_live;
            self.bt
                .pairing
                .on_start_pairing(&self.bt.devices, clock.now);
            let active_mac = connected_bt_mac(&self.bt.devices);
            if carplay_live {
                self.teardown_local_carplay_video(clock.elapsed_s);
            }
            self.subsys.on_set_pairing_mode(true);
            self.subsys.on_disconnect_carplay_session(
                active_mac,
                false,
                carplay_live,
                clock.now_ms,
                &mut self.engine,
                clock.elapsed_s,
            );
            self.engine.disarm_boot_auto_launch();
            self.engine.set_pairing_state(true, 120.0, false, "");
            self.subsys.push_hal(HalCommand::BtStartPairing);
        } else {
            self.bt.pairing.on_cancel_pairing(false, clock.now);
            self.subsys.on_set_pairing_mode(false);
            self.engine.set_pairing_state(false, 0.0, false, "");
            self.subsys.push_hal(HalCommand::BtCancelPairing);
        }
    }

    fn dispatch_udp_map_event(&mut self, uev: UiEvent, clock: FrameClock) {
        match uev {
            UiEvent::MapZoom(z) => self
                .engine
                .handle_input(KodoInput::MapSetZoom(z), clock.elapsed_s),
            UiEvent::MapOrientationNorthUp(nu) => self.engine.handle_input(
                KodoInput::MapSetOrientation(if nu {
                    MapOrientation::NorthUp
                } else {
                    MapOrientation::HeadingUp
                }),
                clock.elapsed_s,
            ),
            UiEvent::MapRecenter => self
                .engine
                .handle_input(KodoInput::MapRecenter, clock.elapsed_s),
            UiEvent::MapGps {
                lat_deg,
                lon_deg,
                heading_deg,
                speed_mps,
            } => {
                if let Some(coord) = GeoCoord::new(lat_deg, lon_deg)
                    && let Some(ref mut rt) = self.map_rt
                {
                    let fix = GpsFix {
                        coord,
                        speed_mps,
                        heading_deg,
                        horizontal_accuracy_m: 5.0,
                        timestamp_ms: clock.now_ms,
                    };
                    rt.on_gps_fix(fix, &mut self.engine, clock.elapsed_s);
                }
            }
            UiEvent::MapGpsClear => {
                if let Some(ref mut rt) = self.map_rt {
                    rt.on_gps_lost(&mut self.engine, clock.elapsed_s);
                }
            }
            UiEvent::MapLoadPack(p) => {
                if let Some(ref mut rt) = self.map_rt {
                    rt.request_load_pack_path(p.into());
                }
            }
            UiEvent::MapDemo(cmd) => {
                if let Some(ref mut rt) = self.map_rt {
                    match cmd.as_str() {
                        "madison" => rt.request_bench_madison_fixture(),
                        "route" => {
                            let _ = rt.start_bench_madison_sample_route(
                                &mut self.engine,
                                clock.elapsed_s,
                            );
                        }
                        "clear" | "off" => {
                            let c = rt.clear_pack_and_route(&mut self.engine, clock.elapsed_s);
                            self.subsys.on_native_nav_cancelled(c.is_some());
                        }
                        "rescan" => rt.request_rescan(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}
