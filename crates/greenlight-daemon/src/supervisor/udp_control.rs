// SPDX-License-Identifier: GPL-3.0-or-later
//! Thin local UDP bench/HIL `glctl` adapter (`127.0.0.1:49875`) feeding the exact same
//! `InputPipeline`, `BtAction`, canonical settings, and `KodoEngine` pipelines as live car inputs.

use super::FrameClock;
use super::bt_actions::BtAction;
use super::ctx::SupervisorCtx;
use super::input_dispatch::{InputTargets, UdpTouchEvent, compute_in_live_carplay_state};
use crate::input::{UiEvent, UiViewTarget};
use crate::kodo_host::{apply_daemon_view_to_kodo, apply_radio_mode_to_kodo};
use crate::pairing::TimezoneChoice;
use greenlight_carplay::{CommanderHomeMapping, FavoritesMapping, NightModeOverride};
use greenlight_kodo::state::{
    CARPLAY_ROW_COMMANDER_HOME, CAT_CARPLAY, CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF,
    DISPLAY_ROW_ILLUMINATION, DISPLAY_ROW_TIMEZONE, DISPLAY_ROW_WAKE_FOR_NAV, KodoEngine,
    KodoInput, MapOrientation,
};
use greenlight_maps::{GeoCoord, GpsFix};
use mzd_protocol::HalCommand;

impl SupervisorCtx {
    pub(super) fn drain_udp_events(
        &mut self,
        clock: FrameClock,
        screen_off: bool,
        in_live_carplay: &mut bool,
        udp_batch: &mut Vec<UiEvent>,
    ) {
        self.input.drain_udp_into(udp_batch);
        for uev in udp_batch.drain(..) {
            self.dispatch_udp_event(uev, clock, screen_off, in_live_carplay);
        }
    }

    fn refresh_live_carplay_hid(&self, screen_off: bool, in_live_carplay: &mut bool) {
        *in_live_carplay = compute_in_live_carplay_state(
            &self.engine,
            self.motion.rev_hw,
            self.video.is_carplay_live(),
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
        let rev_hw = self.motion.rev_hw;
        let carplay_live = self.video.is_carplay_live();
        let compute_live =
            |eng: &KodoEngine| compute_in_live_carplay_state(eng, rev_hw, carplay_live, screen_off);

        match uev {
            UiEvent::Knob(d) => self.input.forward_rotary(
                d,
                *in_live_carplay,
                clock.elapsed_s,
                &self.ui_rec,
                &mut self.engine,
            ),
            UiEvent::Volume(d) => {
                let _ = self.hal.send_hal(HalCommand::AdjustVolume {
                    delta: i32::from(d),
                });
            }
            UiEvent::Key { key, pressed } => {
                let mut targets = InputTargets {
                    ui_rec: &self.ui_rec,
                    subsys: &mut self.subsys,
                    audio_player: self.usb_audio.player.as_mut(),
                    engine: &mut self.engine,
                };
                self.input.dispatch_key(
                    key,
                    pressed,
                    clock,
                    in_live_carplay,
                    &mut targets,
                    &compute_live,
                );
            }
            UiEvent::Touch { slot, down, x, y } => {
                let mut targets = InputTargets {
                    ui_rec: &self.ui_rec,
                    subsys: &mut self.subsys,
                    audio_player: self.usb_audio.player.as_mut(),
                    engine: &mut self.engine,
                };
                self.input.dispatch_udp_touch(
                    UdpTouchEvent { slot, down, x, y },
                    clock,
                    in_live_carplay,
                    &mut targets,
                    &compute_live,
                );
            }
            UiEvent::SetView(target) => {
                self.apply_udp_view(target, clock, screen_off, in_live_carplay);
            }
            UiEvent::SetRadioMode(on) => {
                self.apply_udp_radio_mode(on, clock, screen_off, in_live_carplay);
            }
            UiEvent::SetBrightnessPct(pct) => {
                self.storage.settings_mut().day_brightness_pct = pct.clamp(5, 100);
                let _ = self
                    .hal
                    .send_hal(HalCommand::SetBrightness { percent: pct });
            }
            UiEvent::SetReverseOverride(on) => self.motion.rev_override = on,
            UiEvent::SetNightOverride(ov) => self.apply_udp_night_override(ov),
            UiEvent::SetAutoScreenOffSecs(secs) => self.apply_udp_auto_screen_off(secs),
            UiEvent::SetWakeForNav(w) => {
                self.dispatch_setting_change(CAT_DISPLAY, DISPLAY_ROW_WAKE_FOR_NAV, i32::from(w));
                self.engine
                    .set_setting_toggle_silent(CAT_DISPLAY, DISPLAY_ROW_WAKE_FOR_NAV, w);
            }
            UiEvent::SetCommanderMapping { home, favorites } => {
                self.apply_udp_commander_mapping(home, favorites);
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
            UiEvent::SetBtPairing(true) => {
                self.dispatch_bt_action(BtAction::StartPairing, clock);
                self.engine.disarm_boot_auto_launch();
                self.engine.set_pairing_state(true, 120.0, false, "");
            }
            UiEvent::SetBtPairing(false) => {
                self.dispatch_bt_action(BtAction::CancelPairing { expired: false }, clock);
                self.engine.set_pairing_state(false, 0.0, false, "");
            }
            UiEvent::ClearPairings => self.dispatch_bt_action(BtAction::ClearAll, clock),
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
            } => self.apply_udp_map_gps(lat_deg, lon_deg, heading_deg, speed_mps, clock),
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
            UiEvent::MapDemo(cmd) => self.handle_udp_map_demo(&cmd, clock.elapsed_s),
        }
    }

    fn apply_udp_view(
        &mut self,
        target: UiViewTarget,
        clock: FrameClock,
        screen_off: bool,
        in_live_carplay: &mut bool,
    ) {
        apply_daemon_view_to_kodo(&mut self.engine, target, clock.elapsed_s);
        self.subsys.sync_local_screen_owner(
            self.engine.frame().screen,
            clock.now_ms,
            &mut self.engine,
            clock.elapsed_s,
        );
        self.refresh_live_carplay_hid(screen_off, in_live_carplay);
    }

    fn apply_udp_radio_mode(
        &mut self,
        on: bool,
        clock: FrameClock,
        screen_off: bool,
        in_live_carplay: &mut bool,
    ) {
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

    fn apply_udp_night_override(&mut self, ov: NightModeOverride) {
        let val = match ov {
            NightModeOverride::AutoCarSync => 0,
            NightModeOverride::ForceNight => 1,
            NightModeOverride::ForceDay => 2,
        };
        self.dispatch_setting_change(CAT_DISPLAY, DISPLAY_ROW_ILLUMINATION, val);
        self.engine.set_setting_cycle_silent(
            CAT_DISPLAY,
            DISPLAY_ROW_ILLUMINATION,
            self.storage.settings().illumination_cycle_idx(),
        );
    }

    fn apply_udp_auto_screen_off(&mut self, secs: u16) {
        let cycle = match secs {
            15 => 1,
            30 => 2,
            60 => 3,
            120 => 4,
            _ => 0,
        };
        self.dispatch_setting_change(CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF, cycle);
        self.engine.set_setting_cycle_silent(
            CAT_DISPLAY,
            DISPLAY_ROW_AUTO_SCREEN_OFF,
            self.storage.settings().screen_off_cycle_idx(),
        );
    }

    fn apply_udp_commander_mapping(
        &mut self,
        home: CommanderHomeMapping,
        favorites: FavoritesMapping,
    ) {
        self.storage
            .settings_mut()
            .set_commander_mapping(home, favorites);
        let idx = self.storage.settings().commander_home_cycle_idx();
        self.dispatch_setting_change(CAT_CARPLAY, CARPLAY_ROW_COMMANDER_HOME, idx as i32);
        self.engine
            .set_setting_cycle_silent(CAT_CARPLAY, CARPLAY_ROW_COMMANDER_HOME, idx);
    }

    fn apply_udp_map_gps(
        &mut self,
        lat_deg: f64,
        lon_deg: f64,
        heading_deg: f32,
        speed_mps: f32,
        clock: FrameClock,
    ) {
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

    fn handle_udp_map_demo(&mut self, cmd: &str, elapsed_s: f64) {
        let Some(ref mut rt) = self.map_rt else {
            return;
        };
        match cmd {
            "madison" => rt.request_bench_madison_fixture(),
            "route" => {
                let _ = rt.start_bench_madison_sample_route(&mut self.engine, elapsed_s);
            }
            "clear" | "off" => {
                let c = rt.clear_pack_and_route(&mut self.engine, elapsed_s);
                self.subsys.on_native_nav_cancelled(c.is_some());
            }
            "rescan" => rt.request_rescan(),
            _ => {}
        }
    }
}
