// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-1 `/run/mzd/input.sock` batch dispatch, CarPlay HID focus routing, USB audio polling,
//! and subsystem directive draining.

use super::FrameClock;
use super::ctx::SupervisorCtx;
use crate::carplay_hid::{
    CarPlayHidReport, CarPlayHidSender, CarPlayHidState, CarPlayKeyResult, emit_carplay_hid_report,
};
use crate::media::{self, UsbAudioPlayer};
use crate::subsystems::{DaemonDirective, GuestSubsystems};
use greenlight_daemon::multitouch::{
    MultiTouchRouter, TouchTimestampClock, same_ts_touch_batch_len,
};
use greenlight_daemon::realtime_input::RealtimeInputBridge;
use greenlight_kodo::state::{KodoEngine, KodoInput, LifecycleOpState, Screen, TouchEventKind};
use greenlight_recorder::{FlightEmitter, FlightEvent};
use mzd_protocol::{
    CarKey as MzdCarKey, INPUT_FLAG_STEALTH_DARK, INPUT_FLAG_WAKE_CONSUMED, InputKind, InputPhase,
    MzdInputEvent, RotaryId,
};
use std::time::Instant;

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

pub(super) fn sync_carplay_hid_live(
    live: bool,
    carplay_hid: &mut CarPlayHidState,
    multitouch: &mut MultiTouchRouter,
    input_bridge: Option<&RealtimeInputBridge>,
    hid_sender: &CarPlayHidSender,
    ui_rec: &FlightEmitter,
) {
    if let Some(bridge) = input_bridge {
        if let Some(rel) = bridge.set_live_carplay(live) {
            emit_knob_hid_event(ui_rec, rel);
        }
        let _ = carplay_hid.set_live(false);
        return;
    }
    if !live
        && multitouch.any_down()
        && let Some(lift_pkt) = multitouch.release_all_for_carplay()
    {
        hid_sender.send(&lift_pkt);
    }
    if let Some(rel) = carplay_hid.set_live(live) {
        emit_carplay_hid_report(hid_sender, ui_rec, rel);
    }
}

/// Borrowed state needed to dispatch Layer-1 `/run/mzd/input.sock` events and subsystem directives.
pub(super) struct InputDispatchCtx<'a> {
    pub(super) in_live_carplay: &'a mut bool,
    pub(super) touch_clock: &'a mut TouchTimestampClock,
    pub(super) multitouch: &'a mut MultiTouchRouter,
    pub(super) input_bridge: Option<&'a RealtimeInputBridge>,
    pub(super) native_touch_down: &'a mut bool,
    pub(super) carplay_hid: &'a mut CarPlayHidState,
    pub(super) hid_sender: &'a CarPlayHidSender,
    pub(super) ui_rec: &'a FlightEmitter,
    pub(super) subsys: &'a mut GuestSubsystems,
    pub(super) audio_player: Option<&'a mut UsbAudioPlayer>,
    pub(super) engine: &'a mut KodoEngine,
}

impl InputDispatchCtx<'_> {
    fn sync_hid_live(&mut self) {
        sync_carplay_hid_live(
            *self.in_live_carplay,
            self.carplay_hid,
            self.multitouch,
            self.input_bridge,
            self.hid_sender,
            self.ui_rec,
        );
    }

    fn drain_directives(&mut self, elapsed_s: f64) {
        drain_subsys_directives(
            self.subsys,
            self.carplay_hid,
            self.input_bridge,
            self.hid_sender,
            self.ui_rec,
            self.audio_player.as_deref_mut(),
            self.engine,
            elapsed_s,
        );
    }
}

/// Batch-aware dispatcher for 16-byte Layer-1 `/run/mzd/input.sock` slices.
pub(super) fn dispatch_mzd_input_batch<F>(
    events: &[MzdInputEvent],
    clock: FrameClock,
    ctx: &mut InputDispatchCtx<'_>,
    compute_in_live_carplay: &F,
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
        if slice[0].kind == InputKind::Touch as u8 && *ctx.in_live_carplay {
            *ctx.native_touch_down = false;
            if let Some(bridge) = ctx.input_bridge {
                bridge.forward_carplay_touch_batch(slice, clock.now_ms);
            } else {
                let ev_us = ctx.touch_clock.resolve_us(slice[0].ts_ms, clock.now_ms);
                let mt = ctx
                    .multitouch
                    .process_touch_batch(slice, ev_us, true, false);
                if let Some(ref pre) = mt.pre_up_hid {
                    ctx.hid_sender.send(pre);
                }
                if let Some(ref pkt) = mt.primary_hid {
                    ctx.hid_sender.send(pkt);
                }
            }
            continue;
        }
        for &inp in slice {
            dispatch_mzd_input_event(inp, clock, ctx, compute_in_live_carplay);
        }
    }
}

/// Dispatch one 16-byte Layer-1 `/run/mzd/input.sock` event into live CarPlay HID or Kodo.
pub(super) fn dispatch_mzd_input_event<F>(
    inp: MzdInputEvent,
    clock: FrameClock,
    ctx: &mut InputDispatchCtx<'_>,
    compute_in_live_carplay: &F,
) where
    F: Fn(&KodoEngine) -> bool,
{
    if should_skip_l1_input(inp.flags) {
        return;
    }
    match InputKind::try_from(inp.kind) {
        Ok(InputKind::Rotary) => dispatch_l1_rotary(inp, clock.elapsed_s, ctx),
        Ok(InputKind::Button) => dispatch_l1_button(inp, clock, ctx, compute_in_live_carplay),
        Ok(InputKind::Touch) => dispatch_l1_touch(inp, clock, ctx, compute_in_live_carplay),
        Err(_) => {}
    }
}

fn dispatch_l1_rotary(inp: MzdInputEvent, elapsed_s: f64, ctx: &mut InputDispatchCtx<'_>) {
    if !matches!(RotaryId::try_from(inp.code), Ok(RotaryId::Commander)) {
        return;
    }
    let delta = inp.x.clamp(-127, 127) as i8;
    if *ctx.in_live_carplay {
        forward_carplay_rotary(
            i32::from(delta),
            ctx.carplay_hid,
            ctx.input_bridge,
            ctx.hid_sender,
            ctx.ui_rec,
        );
    } else {
        ctx.engine
            .handle_input(KodoInput::CommanderRotate(delta), elapsed_s);
    }
}

fn dispatch_l1_button<F>(
    inp: MzdInputEvent,
    clock: FrameClock,
    ctx: &mut InputDispatchCtx<'_>,
    compute_in_live_carplay: &F,
) where
    F: Fn(&KodoEngine) -> bool,
{
    let Ok(key) = MzdCarKey::try_from(inp.code) else {
        return;
    };
    let pressed = inp.phase == InputPhase::Down as u8;
    if *ctx.in_live_carplay && CarPlayHidState::is_carplay_key(key) {
        forward_carplay_key(
            key,
            pressed,
            clock.now,
            ctx.carplay_hid,
            ctx.input_bridge,
            ctx.hid_sender,
            ctx.ui_rec,
        );
    } else {
        ctx.subsys
            .handle_button(key, pressed, clock.now_ms, ctx.engine, clock.elapsed_s);
        ctx.drain_directives(clock.elapsed_s);
        *ctx.in_live_carplay = compute_in_live_carplay(ctx.engine);
        ctx.sync_hid_live();
    }
}

fn dispatch_l1_touch<F>(
    inp: MzdInputEvent,
    clock: FrameClock,
    ctx: &mut InputDispatchCtx<'_>,
    compute_in_live_carplay: &F,
) where
    F: Fn(&KodoEngine) -> bool,
{
    let slot = inp.code;
    let down = matches!(
        InputPhase::try_from(inp.phase),
        Ok(InputPhase::Down | InputPhase::Move)
    );
    let x = inp.x.clamp(0, 800) as u16;
    let y = inp.y.clamp(0, 480) as u16;
    let ev_us = ctx.touch_clock.resolve_us(inp.ts_ms, clock.now_ms);
    if *ctx.in_live_carplay {
        *ctx.native_touch_down = false;
        if let Some(bridge) = ctx.input_bridge {
            bridge.forward_carplay_touch_batch(&[inp], clock.now_ms);
        } else {
            let mt = ctx
                .multitouch
                .process_single_slot(slot, down, x, y, ev_us, true, false);
            if let Some(ref pre) = mt.pre_up_hid {
                ctx.hid_sender.send(pre);
            }
            if let Some(ref pkt) = mt.primary_hid {
                ctx.hid_sender.send(pkt);
            }
        }
        return;
    }

    if ctx.multitouch.any_down()
        && let Some(lift_pkt) = ctx.multitouch.release_all_for_carplay()
    {
        ctx.hid_sender.send(&lift_pkt);
    } else {
        ctx.multitouch.reset();
    }
    if slot != 0 {
        return;
    }
    if let Some(kind) = resolve_native_touch_kind(inp.phase, ctx.native_touch_down) {
        let touch_ts_s = (ev_us as f64) * 1e-6;
        ctx.engine.handle_input(
            KodoInput::Touch {
                kind,
                x: f32::from(x),
                y: f32::from(y),
            },
            touch_ts_s,
        );
        *ctx.in_live_carplay = compute_in_live_carplay(ctx.engine);
        ctx.sync_hid_live();
    }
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

pub(super) fn forward_carplay_rotary(
    delta: i32,
    carplay_hid: &mut CarPlayHidState,
    input_bridge: Option<&RealtimeInputBridge>,
    hid_sender: &CarPlayHidSender,
    ui_rec: &FlightEmitter,
) {
    if let Some(bridge) = input_bridge {
        if let Some((rep, cnt)) = bridge.forward_carplay_rotary(delta) {
            for _ in 0..cnt {
                emit_knob_hid_event(ui_rec, rep);
            }
        }
    } else if let Some((rep, cnt)) = carplay_hid.handle_rotary(delta) {
        for _ in 0..cnt {
            emit_carplay_hid_report(hid_sender, ui_rec, rep);
        }
    }
}

pub(super) fn forward_carplay_key(
    key: MzdCarKey,
    pressed: bool,
    now: Instant,
    carplay_hid: &mut CarPlayHidState,
    input_bridge: Option<&RealtimeInputBridge>,
    hid_sender: &CarPlayHidSender,
    ui_rec: &FlightEmitter,
) {
    if let Some(bridge) = input_bridge {
        if let Some(rep) = bridge.forward_carplay_key(key, pressed, now) {
            emit_knob_hid_event(ui_rec, rep);
        }
    } else if let CarPlayKeyResult::Send(rep) = carplay_hid.handle_key(key, pressed, now) {
        emit_carplay_hid_report(hid_sender, ui_rec, rep);
    }
}

pub(super) fn drain_subsys_directives(
    subsys: &mut GuestSubsystems,
    carplay_hid: &mut CarPlayHidState,
    input_bridge: Option<&RealtimeInputBridge>,
    hid_sender: &CarPlayHidSender,
    ui_rec: &FlightEmitter,
    mut audio_player: Option<&mut UsbAudioPlayer>,
    engine: &mut KodoEngine,
    elapsed_s: f64,
) {
    while let Some(dir) = subsys.outbox_directives.pop_front() {
        match dir {
            DaemonDirective::CarPlayHidHome { pressed } => {
                if let Some(bridge) = input_bridge {
                    if let Some(rep) = bridge.set_carplay_home(pressed) {
                        emit_knob_hid_event(ui_rec, rep);
                    }
                } else if let Some(rep) = carplay_hid.set_home(pressed) {
                    emit_carplay_hid_report(hid_sender, ui_rec, rep);
                }
            }
            DaemonDirective::CarPlayHidBack { pressed } => {
                if let Some(bridge) = input_bridge {
                    if let Some(rep) = bridge.set_carplay_back(pressed) {
                        emit_knob_hid_event(ui_rec, rep);
                    }
                } else if let Some(rep) = carplay_hid.set_back(pressed) {
                    emit_carplay_hid_report(hid_sender, ui_rec, rep);
                }
            }
            DaemonDirective::StopNativeUsbAudio => {
                if let Some(ap) = audio_player.as_deref_mut() {
                    ap.yield_to_projection();
                }
            }
            DaemonDirective::PauseNativeUsbAudio => {
                if let Some(ap) = audio_player.as_deref_mut() {
                    ap.on_transient_focus_lost();
                }
            }
            DaemonDirective::ResumeNativeUsbAudio => {
                if let Some(ap) = audio_player.as_deref_mut() {
                    ap.on_transient_focus_regained();
                }
            }
            DaemonDirective::ForwardToKodo(hk) => {
                engine.handle_input(KodoInput::KeyPress(hk), elapsed_s);
            }
            DaemonDirective::ForwardKeyReleaseToKodo(hk) => {
                engine.handle_input(KodoInput::KeyRelease(hk), elapsed_s);
            }
        }
    }
}

pub(super) fn compute_in_live_carplay_state(
    engine: &KodoEngine,
    rev_hw: bool,
    carplay_live: bool,
    screen_off: bool,
) -> bool {
    let modal_overlay_active = !rev_hw
        && (engine.frame().confirm_active.is_some()
            || !matches!(engine.frame().lifecycle_op_visible, LifecycleOpState::Idle));
    !rev_hw
        && !modal_overlay_active
        && engine.frame().screen == Screen::CarPlay
        && carplay_live
        && !screen_off
}

impl SupervisorCtx {
    pub(super) fn sync_hid_live_now(&mut self, live: bool) {
        sync_carplay_hid_live(
            live,
            &mut self.input.carplay_hid,
            &mut self.input.multitouch,
            self.input.input_bridge.as_ref(),
            &self.input.hid_sender,
            &self.ui_rec,
        );
    }

    pub(super) fn drain_directives_now(&mut self, elapsed_s: f64) {
        drain_subsys_directives(
            &mut self.subsys,
            &mut self.input.carplay_hid,
            self.input.input_bridge.as_ref(),
            &self.input.hid_sender,
            &self.ui_rec,
            self.usb_audio.player.as_mut(),
            &mut self.engine,
            elapsed_s,
        );
    }

    /// Steps 5f–5i: poll native USB audio, tick 60 Hz Guest subsystems, drain `/run/mzd/input.sock`
    /// and local UDP `glctl` bench events, and flush subsystem directives.
    pub(super) fn process_input_and_udp(&mut self, clock: FrameClock, screen_off: bool) {
        self.poll_usb_audio(clock.elapsed_s);
        self.subsys
            .tick(clock.now_ms, &mut self.engine, clock.elapsed_s);

        let rev_hw = self.motion.rev_hw;
        let carplay_live = self.cp_video.last_carplay_live;
        let compute_live =
            |eng: &KodoEngine| compute_in_live_carplay_state(eng, rev_hw, carplay_live, screen_off);
        let mut in_live_carplay = compute_live(&self.engine);
        self.sync_hid_live_now(in_live_carplay);

        self.subsys.sync_post_idr_gate_to_engine(&mut self.engine);
        if let Some(ref bridge) = self.input.input_bridge {
            bridge.drain_for_ui(&mut self.input.input_batch);
        } else {
            self.mzd.drain_input(&mut self.input.input_batch);
        }
        {
            let mut dispatch_ctx = InputDispatchCtx {
                in_live_carplay: &mut in_live_carplay,
                touch_clock: &mut self.input.touch_clock,
                multitouch: &mut self.input.multitouch,
                input_bridge: self.input.input_bridge.as_ref(),
                native_touch_down: &mut self.input.native_touch_down,
                carplay_hid: &mut self.input.carplay_hid,
                hid_sender: &self.input.hid_sender,
                ui_rec: &self.ui_rec,
                subsys: &mut self.subsys,
                audio_player: self.usb_audio.player.as_mut(),
                engine: &mut self.engine,
            };
            dispatch_mzd_input_batch(
                &self.input.input_batch,
                clock,
                &mut dispatch_ctx,
                &compute_live,
            );
        }
        self.input.input_batch.clear();
        self.subsys.sync_post_idr_gate_to_engine(&mut self.engine);

        self.drain_udp_events(clock, screen_off, &mut in_live_carplay);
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
