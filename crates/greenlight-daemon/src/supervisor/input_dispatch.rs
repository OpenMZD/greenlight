// SPDX-License-Identifier: GPL-3.0-or-later
//! Owning Layer-1 `/run/mzd/input.sock` + CarPlay HID input pipeline (`InputPipeline`),
//! USB audio polling, and subsystem directive draining.
//!
//! `RealtimeInputBridge` is the single CarPlay HID / multitouch owner (zero inline 60 Hz HID
//! fallback). Both Layer-1 `/run/mzd/input.sock` and local UDP `glctl` bench commands route
//! through `InputPipeline`.

use super::FrameClock;
use super::ctx::SupervisorCtx;
use crate::carplay_hid::{CarPlayHidReport, CarPlayHidSender, CarPlayHidState};
use crate::input::UiEvent;
use crate::media::{self, UsbAudioPlayer};
use crate::subsystems::{DaemonDirective, GuestSubsystems};
use greenlight_daemon::multitouch::{TouchTimestampClock, same_ts_touch_batch_len};
use greenlight_daemon::realtime_input::RealtimeInputBridge;
use greenlight_kodo::state::{
    AudioSource, KodoEngine, KodoInput, LifecycleOpState, Screen, TouchEventKind,
};
use greenlight_recorder::{FlightEmitter, FlightEvent};
use mzd_protocol::{
    CarKey as MzdCarKey, INPUT_FLAG_STEALTH_DARK, INPUT_FLAG_WAKE_CONSUMED, InputClient, InputKind,
    InputPhase, MzdInputEvent, RotaryId,
};
use std::collections::VecDeque;
use std::os::unix::io::RawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(super) fn should_skip_l1_input(flags: u8) -> bool {
    (flags & (INPUT_FLAG_WAKE_CONSUMED | INPUT_FLAG_STEALTH_DARK)) != 0
}

pub(super) fn emit_knob_hid_event(ui_rec: &FlightEmitter, report: CarPlayHidReport) {
    ui_rec.emit(FlightEvent::KnobHid {
        sel: report.sel,
        back: report.back,
        home: report.home,
        dx: report.dx,
        dy: report.dy,
        wheel: report.wheel,
    });
}

pub(super) fn compute_in_live_carplay_state(
    engine: &KodoEngine,
    carplay_live: bool,
    screen_off: bool,
) -> bool {
    let rev_hw = engine.hw_reverse_engaged();
    let modal_overlay_active = !rev_hw
        && (engine.frame().confirm.active.is_some()
            || !matches!(engine.frame().lifecycle_op_visible, LifecycleOpState::Idle));
    !rev_hw
        && !modal_overlay_active
        && engine.frame().screen == Screen::CarPlay
        && carplay_live
        && !screen_off
}

fn resolve_native_touch_kind(phase: u8, native_touch_down: &mut bool) -> Option<TouchEventKind> {
    match InputPhase::try_from(phase) {
        Ok(InputPhase::Down) => {
            *native_touch_down = true;
            Some(TouchEventKind::Down)
        }
        Ok(InputPhase::Move) => (*native_touch_down).then_some(TouchEventKind::Move),
        Ok(InputPhase::Up) if *native_touch_down => {
            *native_touch_down = false;
            Some(TouchEventKind::Up)
        }
        Ok(InputPhase::Cancel) if *native_touch_down => {
            *native_touch_down = false;
            Some(TouchEventKind::Cancel)
        }
        Ok(InputPhase::Up | InputPhase::Cancel) | Err(_) => None,
    }
}

/// Single-slot touch payload forwarded from local UDP `glctl` bench commands.
#[derive(Clone, Copy)]
pub(super) struct UdpTouchEvent {
    pub(super) slot: u8,
    pub(super) down: bool,
    pub(super) x: u16,
    pub(super) y: u16,
}

/// Non-input targets touched while dispatching `/run/mzd/input.sock` and UDP events.
pub(super) struct InputTargets<'a> {
    pub(super) ui_rec: &'a FlightEmitter,
    pub(super) subsys: &'a mut GuestSubsystems,
    pub(super) audio_player: Option<&'a mut UsbAudioPlayer>,
    pub(super) engine: &'a mut KodoEngine,
}

/// Owning controller for `RealtimeInputBridge`, native 100 Hz LVDS touch tracking, CarPlay HID
/// focus synchronization, and local UDP `glctl` event ingress.
pub(super) struct InputPipeline {
    hid_sender: Arc<CarPlayHidSender>,
    bridge: RealtimeInputBridge,
    touch_clock: TouchTimestampClock,
    native_touch_down: bool,
    udp_events: Arc<Mutex<VecDeque<UiEvent>>>,
}

impl InputPipeline {
    /// Spawn the mandatory real-time `gl-input-rt` input pump taking ownership of `/run/mzd/input.sock`.
    pub(super) fn spawn(
        run_dir: PathBuf,
        initial_client: Option<InputClient>,
    ) -> Result<Self, String> {
        Self::spawn_with_hid(run_dir, initial_client, Arc::new(CarPlayHidSender::open()))
    }

    pub(super) fn spawn_with_hid(
        run_dir: PathBuf,
        initial_client: Option<InputClient>,
        hid_sender: Arc<CarPlayHidSender>,
    ) -> Result<Self, String> {
        let bridge =
            RealtimeInputBridge::spawn(run_dir, initial_client, Arc::clone(&hid_sender), false)
                .map_err(|(e, _)| format!("RealtimeInputBridge spawn failed: {e}"))?;
        Ok(Self {
            hid_sender,
            bridge,
            touch_clock: TouchTimestampClock::new(),
            native_touch_down: false,
            udp_events: Arc::new(Mutex::new(VecDeque::new())),
        })
    }

    pub(super) fn wake_raw_fd(&self) -> RawFd {
        self.bridge.wake_raw_fd()
    }

    pub(super) fn clone_udp_queue(&self) -> Arc<Mutex<VecDeque<UiEvent>>> {
        Arc::clone(&self.udp_events)
    }

    pub(super) fn reset_hid_session_log(&self) {
        self.hid_sender.reset_session_log();
    }

    pub(super) fn drain_udp_into(&self, out: &mut Vec<UiEvent>) {
        out.clear();
        if let Ok(mut q) = self.udp_events.lock() {
            while let Some(ev) = q.pop_front() {
                out.push(ev);
            }
        }
    }

    pub(super) fn sync_carplay_hid_live(&self, live: bool, ui_rec: &FlightEmitter) {
        if let Some(rel) = self.bridge.set_live_carplay(live) {
            emit_knob_hid_event(ui_rec, rel);
        }
    }

    pub(super) fn drain_l1_for_ui(&self, out: &mut Vec<MzdInputEvent>) {
        self.bridge.drain_for_ui(out);
    }

    pub(super) fn forward_rotary(
        &self,
        delta: i8,
        in_live_carplay: bool,
        elapsed_s: f64,
        ui_rec: &FlightEmitter,
        engine: &mut KodoEngine,
    ) {
        if in_live_carplay {
            if let Some((rep, cnt)) = self.bridge.forward_carplay_rotary(i32::from(delta)) {
                for _ in 0..cnt {
                    emit_knob_hid_event(ui_rec, rep);
                }
            }
        } else {
            engine.handle_input(KodoInput::CommanderRotate(delta), elapsed_s);
        }
    }

    pub(super) fn dispatch_key<F>(
        &self,
        key: MzdCarKey,
        pressed: bool,
        clock: FrameClock,
        in_live_carplay: &mut bool,
        targets: &mut InputTargets<'_>,
        compute_live: &F,
    ) where
        F: Fn(&KodoEngine) -> bool,
    {
        if *in_live_carplay && CarPlayHidState::is_carplay_key(key) {
            if let Some(rep) = self.bridge.forward_carplay_key(key, pressed, clock.now) {
                emit_knob_hid_event(targets.ui_rec, rep);
            }
        } else {
            targets.subsys.handle_button(
                key,
                pressed,
                clock.now_ms,
                targets.engine,
                clock.elapsed_s,
            );
            self.drain_directives(targets, clock.elapsed_s);
            *in_live_carplay = compute_live(targets.engine);
            self.sync_carplay_hid_live(*in_live_carplay, targets.ui_rec);
        }
    }

    pub(super) fn dispatch_udp_touch<F>(
        &mut self,
        touch: UdpTouchEvent,
        clock: FrameClock,
        in_live_carplay: &mut bool,
        targets: &mut InputTargets<'_>,
        compute_live: &F,
    ) where
        F: Fn(&KodoEngine) -> bool,
    {
        if *in_live_carplay {
            self.native_touch_down = false;
            self.bridge.forward_carplay_single_slot(
                touch.slot,
                touch.down,
                touch.x,
                touch.y,
                clock.now_ms,
            );
            return;
        }
        if touch.slot != 0 {
            return;
        }
        let phase = if touch.down {
            if self.native_touch_down {
                InputPhase::Move
            } else {
                InputPhase::Down
            }
        } else {
            InputPhase::Up
        };
        if let Some(kind) = resolve_native_touch_kind(phase as u8, &mut self.native_touch_down) {
            targets.engine.handle_input(
                KodoInput::Touch {
                    kind,
                    x: f32::from(touch.x),
                    y: f32::from(touch.y),
                },
                clock.elapsed_s,
            );
            *in_live_carplay = compute_live(targets.engine);
            self.sync_carplay_hid_live(*in_live_carplay, targets.ui_rec);
        }
    }

    /// Batch-aware dispatcher for 16-byte Layer-1 `/run/mzd/input.sock` slices.
    pub(super) fn dispatch_l1_batch<F>(
        &mut self,
        events: &[MzdInputEvent],
        clock: FrameClock,
        in_live_carplay: &mut bool,
        targets: &mut InputTargets<'_>,
        compute_live: &F,
    ) where
        F: Fn(&KodoEngine) -> bool,
    {
        let mut idx = 0;
        while idx < events.len() {
            let n = same_ts_touch_batch_len(&events[idx..]);
            let slice = &events[idx..idx + n];
            idx += n;

            if should_skip_l1_input(slice[0].flags) {
                continue;
            }
            if slice[0].kind == InputKind::Touch as u8 && *in_live_carplay {
                self.native_touch_down = false;
                self.bridge.forward_carplay_touch_batch(slice, clock.now_ms);
                continue;
            }
            for &inp in slice {
                self.dispatch_l1_event(inp, clock, in_live_carplay, targets, compute_live);
            }
        }
    }

    /// Dispatch one 16-byte Layer-1 `/run/mzd/input.sock` event into live CarPlay HID or Kodo.
    pub(super) fn dispatch_l1_event<F>(
        &mut self,
        inp: MzdInputEvent,
        clock: FrameClock,
        in_live_carplay: &mut bool,
        targets: &mut InputTargets<'_>,
        compute_live: &F,
    ) where
        F: Fn(&KodoEngine) -> bool,
    {
        if should_skip_l1_input(inp.flags) {
            return;
        }
        match InputKind::try_from(inp.kind) {
            Ok(InputKind::Rotary) => {
                if matches!(RotaryId::try_from(inp.code), Ok(RotaryId::Commander)) {
                    let delta = inp.x.clamp(-127, 127) as i8;
                    self.forward_rotary(
                        delta,
                        *in_live_carplay,
                        clock.elapsed_s,
                        targets.ui_rec,
                        targets.engine,
                    );
                }
            }
            Ok(InputKind::Button) => {
                if let Ok(key) = MzdCarKey::try_from(inp.code) {
                    let pressed = inp.phase == InputPhase::Down as u8;
                    self.dispatch_key(key, pressed, clock, in_live_carplay, targets, compute_live);
                }
            }
            Ok(InputKind::Touch) => {
                self.dispatch_l1_touch(inp, clock, in_live_carplay, targets, compute_live);
            }
            Err(_) => {}
        }
    }

    fn dispatch_l1_touch<F>(
        &mut self,
        inp: MzdInputEvent,
        clock: FrameClock,
        in_live_carplay: &mut bool,
        targets: &mut InputTargets<'_>,
        compute_live: &F,
    ) where
        F: Fn(&KodoEngine) -> bool,
    {
        if *in_live_carplay {
            self.native_touch_down = false;
            self.bridge
                .forward_carplay_touch_batch(&[inp], clock.now_ms);
            return;
        }
        let slot = inp.code;
        if slot != 0 {
            return;
        }
        let x = inp.x.clamp(0, 800) as u16;
        let y = inp.y.clamp(0, 480) as u16;
        let ev_us = self.touch_clock.resolve_us(inp.ts_ms, clock.now_ms);
        if let Some(kind) = resolve_native_touch_kind(inp.phase, &mut self.native_touch_down) {
            let touch_ts_s = (ev_us as f64) * 1e-6;
            targets.engine.handle_input(
                KodoInput::Touch {
                    kind,
                    x: f32::from(x),
                    y: f32::from(y),
                },
                touch_ts_s,
            );
            *in_live_carplay = compute_live(targets.engine);
            self.sync_carplay_hid_live(*in_live_carplay, targets.ui_rec);
        }
    }

    pub(super) fn drain_directives(&self, targets: &mut InputTargets<'_>, elapsed_s: f64) {
        while let Some(dir) = targets.subsys.outbox_directives.pop_front() {
            match dir {
                DaemonDirective::CarPlayHidHome { pressed } => {
                    if let Some(rep) = self.bridge.set_carplay_home(pressed) {
                        emit_knob_hid_event(targets.ui_rec, rep);
                    }
                }
                DaemonDirective::CarPlayHidBack { pressed } => {
                    if let Some(rep) = self.bridge.set_carplay_back(pressed) {
                        emit_knob_hid_event(targets.ui_rec, rep);
                    }
                }
                DaemonDirective::StopNativeUsbAudio => {
                    if let Some(ap) = targets.audio_player.as_deref_mut() {
                        ap.yield_to_projection();
                    }
                }
                DaemonDirective::PauseNativeUsbAudio => {
                    if let Some(ap) = targets.audio_player.as_deref_mut() {
                        ap.on_transient_focus_lost();
                    }
                }
                DaemonDirective::ResumeNativeUsbAudio => {
                    if targets.engine.frame().audio.source == AudioSource::Usb
                        && let Some(ap) = targets.audio_player.as_deref_mut()
                    {
                        ap.on_transient_focus_regained();
                    }
                }
                DaemonDirective::ForwardToKodo(hk) => {
                    targets
                        .engine
                        .handle_input(KodoInput::KeyPress(hk), elapsed_s);
                }
                DaemonDirective::ForwardKeyReleaseToKodo(hk) => {
                    targets
                        .engine
                        .handle_input(KodoInput::KeyRelease(hk), elapsed_s);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn native_touch_down(&self) -> bool {
        self.native_touch_down
    }
}

impl SupervisorCtx {
    pub(super) fn sync_hid_live_now(&self, live: bool) {
        self.input.sync_carplay_hid_live(live, &self.ui_rec);
    }

    pub(super) fn drain_directives_now(&mut self, elapsed_s: f64) {
        let mut targets = InputTargets {
            ui_rec: &self.ui_rec,
            subsys: &mut self.subsys,
            audio_player: self.usb_audio.player.as_mut(),
            engine: &mut self.engine,
        };
        self.input.drain_directives(&mut targets, elapsed_s);
    }

    /// Steps 5f–5i: poll native USB audio, tick 60 Hz Guest subsystems, drain `/run/mzd/input.sock`
    /// and local UDP `glctl` bench events, and flush subsystem directives.
    pub(super) fn process_input_and_udp(
        &mut self,
        clock: FrameClock,
        screen_off: bool,
        input_batch: &mut Vec<MzdInputEvent>,
        udp_batch: &mut Vec<UiEvent>,
    ) {
        self.poll_usb_audio(clock.elapsed_s);
        self.subsys
            .tick(clock.now_ms, &mut self.engine, clock.elapsed_s);

        let carplay_live = self.video.is_carplay_live();
        let compute_live =
            |eng: &KodoEngine| compute_in_live_carplay_state(eng, carplay_live, screen_off);
        let mut in_live_carplay = compute_live(&self.engine);
        self.sync_hid_live_now(in_live_carplay);

        self.input.drain_l1_for_ui(input_batch);
        {
            let mut targets = InputTargets {
                ui_rec: &self.ui_rec,
                subsys: &mut self.subsys,
                audio_player: self.usb_audio.player.as_mut(),
                engine: &mut self.engine,
            };
            self.input.dispatch_l1_batch(
                input_batch,
                clock,
                &mut in_live_carplay,
                &mut targets,
                &compute_live,
            );
        }
        input_batch.clear();

        self.drain_udp_events(clock, screen_off, &mut in_live_carplay, udp_batch);
        self.drain_directives_now(clock.elapsed_s);
    }

    fn poll_usb_audio(&mut self, elapsed_s: f64) {
        let Some(ref mut ap) = self.usb_audio.player else {
            return;
        };
        if let Some((lib_gen, tracks)) =
            media::cached_usb_library_if_newer(self.usb_audio.last_usb_lib_gen)
        {
            self.usb_audio.last_usb_lib_gen = lib_gen;
            ap.load_tracks(tracks);
        }
        let (_audio_playing, _audio_progress) = ap.poll();
        let usb_rms = ap.live_rms();
        let usb_rms_bits = usb_rms.map(f32::to_bits);
        if usb_rms_bits != self.usb_audio.last_usb_rms_bits {
            self.usb_audio.last_usb_rms_bits = usb_rms_bits;
            self.engine
                .handle_input(KodoInput::ExternalAudioRms(usb_rms), elapsed_s);
        }
    }
}
