// SPDX-License-Identifier: GPL-3.0-or-later
//! Real-time `< 1 ms`-jitter CarPlay touch, Commander rotary & pure-HID button forwarder (`gl-input-rt`).
//!
//! Decouples `/run/mzd/input.sock -> /run/cprxd/hid.sock` live CarPlay touch, Commander rotary,
//! and pure CarPlay Commander buttons (`CommanderPush`, `Back`, `CommanderLeft/Right/Up/Down`)
//! from the 60 Hz `drmModePageFlip` compositor loop so:
//! - 100 Hz LVDS touch samples arrive at `cprxd` with true real-time spacing (`~10 ms`, never
//!   60 Hz frame bursts that trip `cprxd`'s `< 2 ms` overwrite guard and flatten fling velocity),
//!   while batching same-`ts_ms` contacts into atomic `"MT"` datagrams for 2-finger pinch/zoom.
//! - Commander rotary clicks (`InputKind::Rotary`, `RotaryId::Commander`) and the 6 pure CarPlay
//!   HID buttons (`CarPlayHidState::is_carplay_key`) forward straight to `/run/cprxd/hid.sock` in
//!   `< 1 ms` (never waiting up to 16.67 ms for VSync!), sharing one authoritative lock-serialized
//!   `CarPlayHidState` (preserving held chords, `35 ms` bounce debounce, and clean release).
//!
//! Safety & race-freedom invariants:
//! - Non-HID/mode-arbitrated buttons (`Home`, `Nav`, `Music`, `Favorites`, SWC, etc.) ALWAYS flow
//!   to `ui_queue` for `ButtonRouter` long-press / mode arbitration on the compositor thread.
//! - `InputKind::Touch`, `RotaryId::Commander`, and `CarPlayHidState::is_carplay_key` buttons are
//!   forwarded directly to `/run/cprxd/hid.sock` strictly while `in_live_carplay == true` (verified
//!   inside the single `rt` barrier lock, which also serializes `set_live_carplay(false)` touch
//!   lift + `"K 0 0 0 0 0 0"` button release so no in-flight packet can ever overtake teardown on
//!   CarPlay exit, Reverse, Sleep, or modal overlay).
//! - Non-CarPlay events wake the compositor loop in `< 1 ms` via a non-blocking `O_CLOEXEC`
//!   self-pipe; shutdown wakes `gl-input-rt` immediately via a dedicated stop pipe and joins
//!   cleanly in `Drop`.

mod worker;

use crate::carplay_hid::{CarPlayHidReport, CarPlayHidSender, CarPlayHidState, CarPlayKeyResult};
use crate::log_ts::mono_now_ms;
use crate::multitouch::{MultiTouchRouter, SingleSlotTouch, TouchTimestampClock};
use mzd_protocol::{CarKey, INPUT_SOCK_FILE, InputClient, InputKind, InputPhase, MzdInputEvent};
use std::collections::VecDeque;
use std::io;
use std::os::unix::io::{AsRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;
use worker::{create_nonblocking_cloexec_pipe, drain_pipe, run_rt_input_loop, signal_pipe};

const MAX_UI_QUEUE_LEN: usize = 256;

#[cfg(target_os = "linux")]
fn elevate_rt_input_thread_nice() {
    // SAFETY: `setpriority(PRIO_PROCESS, 0, -10)` only adjusts the calling Linux thread's
    // scheduling priority (best-effort; silently ignored when lacking `CAP_SYS_NICE`).
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -10) };
    if rc == 0 {
        gl_log!("GL_RT_INPUT_THREAD_NICE: nice=-10");
    }
}

struct CarPlayRtState {
    router: MultiTouchRouter,
    clock: TouchTimestampClock,
    hid: CarPlayHidState,
}

impl CarPlayRtState {
    fn new(initial_live_carplay: bool) -> Self {
        let mut hid = CarPlayHidState::default();
        let _ = hid.set_live(initial_live_carplay);
        Self {
            router: MultiTouchRouter::new(),
            clock: TouchTimestampClock::new(),
            hid,
        }
    }
}

pub(super) struct SharedState {
    pub(super) in_live_carplay: AtomicBool,
    pub(super) stop: AtomicBool,
    hid_sender: Arc<CarPlayHidSender>,
    rt: Mutex<CarPlayRtState>,
    ui_queue: Mutex<VecDeque<MzdInputEvent>>,
    ui_dropped: AtomicU64,
    rt_forwarded_batches: AtomicU64,
    rt_forwarded_rotary: AtomicU64,
    rt_forwarded_buttons: AtomicU64,
}

impl SharedState {
    pub(super) fn push_ui_events(&self, events: &[MzdInputEvent], wake_wr: RawFd) {
        if events.is_empty() {
            return;
        }
        let mut q = self.ui_queue.lock().unwrap_or_else(|e| e.into_inner());
        for &ev in events {
            if q.len() >= MAX_UI_QUEUE_LEN {
                // Prefer evicting an older Touch::Move rather than losing a Button or Touch edge.
                if let Some(pos) = q.iter().position(|e| {
                    e.kind == InputKind::Touch as u8 && e.phase == InputPhase::Move as u8
                }) {
                    let _ = q.remove(pos);
                } else {
                    let _ = q.pop_front();
                }
                let n = self.ui_dropped.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(64) {
                    crate::gl_warn!("GL_RT_INPUT_QUEUE_OVERFLOW: dropped_total={n}");
                }
            }
            q.push_back(ev);
        }
        drop(q);
        signal_pipe(wake_wr);
    }

    fn send_hid_report(&self, rep: CarPlayHidReport) {
        let mut wire_buf = [0u8; 32];
        let wire = rep.format_wire_buf(&mut wire_buf);
        self.hid_sender.send(wire);
    }

    pub(super) fn release_active_carplay_inputs(
        &self,
        clear_hid_live: bool,
    ) -> Option<CarPlayHidReport> {
        let mut st = self.rt.lock().unwrap_or_else(|e| e.into_inner());
        if st.router.any_down() {
            if let Some(lift_pkt) = st.router.release_all_for_carplay() {
                self.hid_sender.send(&lift_pkt);
            }
        } else {
            st.router.reset();
        }
        let rel = if clear_hid_live {
            st.hid.set_live(false)
        } else if st.hid.any_held() {
            let r = st.hid.set_live(false);
            let _ = st
                .hid
                .set_live(self.in_live_carplay.load(Ordering::Acquire));
            r
        } else {
            None
        };
        if let Some(rep) = rel {
            self.send_hid_report(rep);
        }
        rel
    }

    pub(super) fn handle_touch_batch_or_queue(&self, batch: &[MzdInputEvent], wake_wr: RawFd) {
        let mut st = self.rt.lock().unwrap_or_else(|e| e.into_inner());
        if self.in_live_carplay.load(Ordering::Acquire) {
            let ev_us = st.clock.resolve_us(batch[0].ts_ms, mono_now_ms());
            let mt = st.router.process_touch_batch(batch, ev_us, true, false);
            if let Some(ref pre) = mt.pre_up_hid {
                self.hid_sender.send(pre);
            }
            if let Some(ref pkt) = mt.primary_hid {
                self.hid_sender.send(pkt);
            }
            self.rt_forwarded_batches.fetch_add(1, Ordering::Relaxed);
            return;
        }
        drop(st);
        self.push_ui_events(batch, wake_wr);
    }

    pub(super) fn handle_commander_rotary_or_queue(&self, ev: MzdInputEvent, wake_wr: RawFd) {
        let delta = i32::from(ev.x.clamp(-127, 127));
        if delta == 0 {
            return;
        }
        // Acquire `rt` barrier lock to serialize strictly against `set_live_carplay(false)` and
        // preserve authoritative held-button chords with zero atomic-mirror races.
        let st = self.rt.lock().unwrap_or_else(|e| e.into_inner());
        if self.in_live_carplay.load(Ordering::Acquire) {
            if let Some((rep, count)) = st.hid.handle_rotary(delta) {
                let mut wire_buf = [0u8; 32];
                let wire = rep.format_wire_buf(&mut wire_buf);
                for _ in 0..count {
                    self.hid_sender.send(wire);
                }
                self.rt_forwarded_rotary
                    .fetch_add(count as u64, Ordering::Relaxed);
            }
            return;
        }
        drop(st);
        self.push_ui_events(&[ev], wake_wr);
    }

    pub(super) fn handle_carplay_button_or_queue(
        &self,
        ev: MzdInputEvent,
        key: CarKey,
        wake_wr: RawFd,
    ) {
        let mut st = self.rt.lock().unwrap_or_else(|e| e.into_inner());
        if self.in_live_carplay.load(Ordering::Acquire) {
            let pressed = ev.phase == InputPhase::Down as u8;
            if let CarPlayKeyResult::Send(rep) = st.hid.handle_key(key, pressed, Instant::now()) {
                self.send_hid_report(rep);
                self.rt_forwarded_buttons.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        drop(st);
        self.push_ui_events(&[ev], wake_wr);
    }
}

/// Dedicated real-time `/run/mzd/input.sock` pump decoupling live CarPlay touch forwarding from
/// the 60 Hz DRM/KMS compositor loop.
pub struct RealtimeInputBridge {
    shared: Arc<SharedState>,
    wake_rd: OwnedFd,
    stop_wr: OwnedFd,
    worker: Option<JoinHandle<()>>,
}

impl RealtimeInputBridge {
    /// Spawn the `gl-input-rt` worker thread taking ownership of any already-connected `InputClient`.
    ///
    /// On failure (e.g. pipe/thread creation error), returns the error together with the original
    /// `Option<InputClient>` so the caller can fail loudly and fall back cleanly to 60 Hz draining.
    pub fn spawn(
        run_dir: PathBuf,
        initial_client: Option<InputClient>,
        hid_sender: Arc<CarPlayHidSender>,
        initial_live_carplay: bool,
    ) -> Result<Self, (io::Error, Option<InputClient>)> {
        let (wake_rd, wake_wr) = match create_nonblocking_cloexec_pipe() {
            Ok(p) => p,
            Err(e) => return Err((e, initial_client)),
        };
        let (stop_rd, stop_wr) = match create_nonblocking_cloexec_pipe() {
            Ok(p) => p,
            Err(e) => return Err((e, initial_client)),
        };

        let shared = Arc::new(SharedState {
            in_live_carplay: AtomicBool::new(initial_live_carplay),
            stop: AtomicBool::new(false),
            hid_sender,
            rt: Mutex::new(CarPlayRtState::new(initial_live_carplay)),
            ui_queue: Mutex::new(VecDeque::with_capacity(64)),
            ui_dropped: AtomicU64::new(0),
            rt_forwarded_batches: AtomicU64::new(0),
            rt_forwarded_rotary: AtomicU64::new(0),
            rt_forwarded_buttons: AtomicU64::new(0),
        });

        let worker_shared = Arc::clone(&shared);
        let sock_path = run_dir.join(INPUT_SOCK_FILE);
        // Wrap `initial_client` in a shared Option only for thread spawn so we can recover it if
        // `Builder::spawn` fails without losing the already-connected socket.
        let client_slot = Arc::new(Mutex::new(initial_client));
        let worker_client = Arc::clone(&client_slot);

        match thread::Builder::new()
            .name("gl-input-rt".into())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                elevate_rt_input_thread_nice();
                let init_client = worker_client
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                run_rt_input_loop(sock_path, init_client, worker_shared, wake_wr, stop_rd);
            }) {
            Ok(handle) => Ok(Self {
                shared,
                wake_rd,
                stop_wr,
                worker: Some(handle),
            }),
            Err(e) => {
                let recovered = client_slot
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .take();
                Err((e, recovered))
            }
        }
    }

    /// Raw FD that becomes readable (`POLLIN`) whenever non-CarPlay UI events enter `ui_queue`.
    pub fn wake_raw_fd(&self) -> RawFd {
        self.wake_rd.as_raw_fd()
    }

    /// Synchronize live CarPlay focus state atomically across touch, rotary, and pure-HID keys.
    ///
    /// - On `live == true`: marks `st.hid.set_live(true)` strictly BEFORE publishing
    ///   `in_live_carplay = true` with `Release` ordering so `gl-input-rt` can never observe
    ///   `in_live_carplay == true && !hid.live`.
    /// - On `live == false`: publishes `in_live_carplay = false` with `Release` ordering FIRST,
    ///   then acquires the `rt` barrier lock and emits any clean touch lift (`"T 0 ..."` /
    ///   `"MT <n> ... 0 ..."`) and `"K 0 0 0 0 0 0"` button release so zero in-flight `gl-input-rt`
    ///   packets can overtake teardown. Returns `Some(ALL_RELEASED)` iff a button release was sent.
    pub fn set_live_carplay(&self, live: bool) -> Option<CarPlayHidReport> {
        if live {
            let mut st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
            let _ = st.hid.set_live(true);
            self.shared.in_live_carplay.store(true, Ordering::Release);
            None
        } else {
            let prev = self.shared.in_live_carplay.swap(false, Ordering::AcqRel);
            if prev {
                self.shared.release_active_carplay_inputs(true)
            } else {
                // Defensive cleanup if a contact or button was somehow left down while `!live`.
                let st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
                let needs_cleanup = st.router.any_down() || st.hid.any_held();
                drop(st);
                if needs_cleanup {
                    self.shared.release_active_carplay_inputs(true)
                } else {
                    let mut st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = st.hid.set_live(false);
                    None
                }
            }
        }
    }

    /// Forward a pure CarPlay Commander key (`CommanderPush`/`Back`/D-pad) through the shared
    /// `CarPlayHidState` (used for local UDP `glctl` and any pre-focus queued `ui_queue` key).
    pub fn forward_carplay_key(
        &self,
        key: CarKey,
        pressed: bool,
        now: Instant,
    ) -> Option<CarPlayHidReport> {
        let mut st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
        if !self.shared.in_live_carplay.load(Ordering::Acquire) {
            return None;
        }
        if let CarPlayKeyResult::Send(rep) = st.hid.handle_key(key, pressed, now) {
            self.shared.send_hid_report(rep);
            Some(rep)
        } else {
            None
        }
    }

    /// Forward a CarPlay Commander rotary detent through the shared `CarPlayHidState` (used for
    /// local UDP `glctl knob` and any pre-focus queued `ui_queue` rotary event).
    pub fn forward_carplay_rotary(&self, delta: i32) -> Option<(CarPlayHidReport, usize)> {
        let st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
        if !self.shared.in_live_carplay.load(Ordering::Acquire) {
            return None;
        }
        let (rep, count) = st.hid.handle_rotary(delta)?;
        let mut wire_buf = [0u8; 32];
        let wire = rep.format_wire_buf(&mut wire_buf);
        for _ in 0..count {
            self.shared.hid_sender.send(wire);
        }
        Some((rep, count))
    }

    /// Update the CarPlay AC Home bit (emitted by `ButtonRouter` short-press Home pulse) inside
    /// the shared `CarPlayHidState` so concurrent rotary/D-pad packets preserve held chords.
    pub fn set_carplay_home(&self, pressed: bool) -> Option<CarPlayHidReport> {
        let mut st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
        let rep = st.hid.set_home(pressed)?;
        self.shared.send_hid_report(rep);
        Some(rep)
    }

    /// Update the CarPlay AC Back bit (emitted by `ButtonRouter`) inside the shared `CarPlayHidState`.
    pub fn set_carplay_back(&self, pressed: bool) -> Option<CarPlayHidReport> {
        let mut st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
        let rep = st.hid.set_back(pressed)?;
        self.shared.send_hid_report(rep);
        Some(rep)
    }

    /// Drain all queued non-CarPlay UI events (Buttons, Rotary, native Touch) into `out`.
    ///
    /// Drains the self-pipe strictly BEFORE locking `ui_queue` so no concurrent wakeup byte from
    /// `gl-input-rt` can ever be lost.
    pub fn drain_for_ui(&self, out: &mut Vec<MzdInputEvent>) {
        out.clear();
        drain_pipe(self.wake_rd.as_raw_fd());
        let mut q = self
            .shared
            .ui_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while let Some(ev) = q.pop_front() {
            out.push(ev);
        }
    }

    /// Route a CarPlay touch batch through the shared `MultiTouchRouter` (e.g. if a touch queued
    /// right before CarPlay focus arrived on the main thread after `in_live_carplay` became true).
    pub fn forward_carplay_touch_batch(&self, batch: &[MzdInputEvent], fallback_now_ms: u64) {
        if batch.is_empty() {
            return;
        }
        let mut st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
        if !self.shared.in_live_carplay.load(Ordering::Acquire) {
            return;
        }
        let ev_us = st.clock.resolve_us(batch[0].ts_ms, fallback_now_ms);
        let mt = st.router.process_touch_batch(batch, ev_us, true, false);
        if let Some(ref pre) = mt.pre_up_hid {
            self.shared.hid_sender.send(pre);
        }
        if let Some(ref pkt) = mt.primary_hid {
            self.shared.hid_sender.send(pkt);
        }
    }

    /// Route a single-slot CarPlay touch (e.g. from local UDP `glctl touch`) through the exact
    /// same `MultiTouchRouter` so `set_live_carplay(false)` releases it cleanly too.
    pub fn forward_carplay_single_slot(
        &self,
        slot: u8,
        down: bool,
        x: u16,
        y: u16,
        fallback_now_ms: u64,
    ) {
        let mut st = self.shared.rt.lock().unwrap_or_else(|e| e.into_inner());
        if !self.shared.in_live_carplay.load(Ordering::Acquire) {
            return;
        }
        let ev_us = st.clock.resolve_us(0, fallback_now_ms);
        let mt =
            st.router
                .process_single_slot(SingleSlotTouch { slot, down, x, y }, ev_us, true, false);
        if let Some(ref pre) = mt.pre_up_hid {
            self.shared.hid_sender.send(pre);
        }
        if let Some(ref pkt) = mt.primary_hid {
            self.shared.hid_sender.send(pkt);
        }
    }

    #[allow(dead_code)]
    pub fn rt_forwarded_batches(&self) -> u64 {
        self.shared.rt_forwarded_batches.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    pub fn rt_forwarded_rotary(&self) -> u64 {
        self.shared.rt_forwarded_rotary.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    pub fn rt_forwarded_buttons(&self) -> u64 {
        self.shared.rt_forwarded_buttons.load(Ordering::Relaxed)
    }
}

impl Drop for RealtimeInputBridge {
    fn drop(&mut self) {
        self.shared.in_live_carplay.store(false, Ordering::Release);
        self.shared.stop.store(true, Ordering::Release);
        signal_pipe(self.stop_wr.as_raw_fd());
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        // Release any active CarPlay touch contacts and held buttons strictly after the worker
        // thread exits so a clean SIGTERM / shutdown mid-input never leaves stuck HID in `cprxd`.
        let _ = self.shared.release_active_carplay_inputs(true);
    }
}

#[cfg(test)]
mod tests;
