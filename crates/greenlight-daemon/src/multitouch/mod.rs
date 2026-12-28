// SPDX-License-Identifier: GPL-3.0-or-later
//! Multi-touch slot state machine (`slot 0..3`) & CarPlay UDP `127.0.0.1:49876` HID router.
//!
//! Preserves 100% backward-compatible `"T <0|1> <x> <y>"` packets for single-finger gestures
//! while unlocking full 2..4-finger multi-touch (`"MT <count> <slot> <down> <x> <y> ..."`) for
//! CarPlay pinch-to-zoom / two-finger gestures, with:
//! - Implicit slot lift detection when a previously-down slot disappears from a valid LVDS frame
//! - `< 50 us` immediate dispatch on any contact Down/Up edge
//! - Pre-lift velocity flush right before release so iOS gesture recognizers see true flick velocity
//! - Relaxed `4.0 ms` burst guard (Drive #9: passes all raw 50 Hz LVDS polls including `<14.5 ms`
//!   UART jitter cleanly into `carplay-rx` v3.8.0's 60 Hz PWL-EMA touch resampler while blocking
//!   sub-4 ms duplicate TTY bursts)
//! - Issue #1 wake-swallowing guard so the first touch waking a dark screen never leaks to CarPlay.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use core::fmt::Write;
use mzd_protocol::{InputKind, InputPhase, MzdInputEvent};

pub const MAX_TOUCH_SLOTS: usize = 4;
pub const TOUCH_MAX_X: u16 = 800;
pub const TOUCH_MAX_Y: u16 = 480;
/// Relaxed burst coalescing guard (4.0 ms): passes every raw 50 Hz LVDS poll (including `<14.5 ms`
/// UART jitter) directly into `carplay-rx` v3.8.0's 60 Hz PWL-EMA resampler while protecting
/// against sub-4 ms back-to-back TTY burst spikes.
pub const TOUCH_MOVE_PACE_US: u64 = 4_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TouchSlot {
    pub down: bool,
    pub x: u16,
    pub y: u16,
}

/// Single-slot touch contact input for [`MultiTouchRouter::process_single_slot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SingleSlotTouch {
    pub slot: u8,
    pub down: bool,
    pub x: u16,
    pub y: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchEdgeLog {
    pub slot: u8,
    pub down: bool,
    pub x: u16,
    pub y: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchRawReport {
    pub slot: u8,
    pub phase: u8,
    pub x: u16,
    pub y: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TouchFrameOutput {
    /// Optional pre-lift move flush packet (sent immediately before `primary_hid` on finger lift).
    pub pre_up_hid: Option<String>,
    /// Primary CarPlay UDP `127.0.0.1:49876` HID packet (`"T ..."` or `"MT ..."`).
    pub primary_hid: Option<String>,
    /// True when a CarPlay move was intentionally held back by the 4.0 ms burst guard.
    pub hid_move_held: bool,
    /// Native Kodo UI touch event (primary slot 0 only when not routing to CarPlay).
    pub native_ui_touch: Option<(u8, bool, u16, u16)>,
    /// Contact Down/Up edge transitions for diagnostic logging.
    pub edges: Vec<TouchEdgeLog>,
    /// Per-slot raw touch telemetry records for Flight Recorder.
    pub raw_reports: Vec<TouchRawReport>,
}

/// Compute the maximal prefix length (`0..=MAX_TOUCH_SLOTS`) of `events` belonging to one
/// simultaneous multi-touch contact batch sharing a non-zero hardware timestamp (`ts_ms`),
/// identical `flags`, and distinct contact slots (`0..MAX_TOUCH_SLOTS`).
///
/// Non-touch events, `ts_ms == 0` events, out-of-range slots, differing flags, or duplicate
/// slots (e.g. `Down` followed by `Up` at the same `ts_ms`) are never coalesced.
pub fn same_ts_touch_batch_len(events: &[MzdInputEvent]) -> usize {
    let Some(first) = events.first() else {
        return 0;
    };
    if first.kind != InputKind::Touch as u8
        || first.ts_ms == 0
        || usize::from(first.code) >= MAX_TOUCH_SLOTS
    {
        return 1;
    }
    let mut seen_slots = 1u8 << first.code;
    let ts = first.ts_ms;
    let flags = first.flags;
    let mut len = 1usize;
    while len < events.len() && len < MAX_TOUCH_SLOTS {
        let ev = &events[len];
        if ev.kind != InputKind::Touch as u8
            || ev.ts_ms != ts
            || ev.flags != flags
            || usize::from(ev.code) >= MAX_TOUCH_SLOTS
        {
            break;
        }
        let bit = 1u8 << ev.code;
        if (seen_slots & bit) != 0 {
            break;
        }
        seen_slots |= bit;
        len += 1;
    }
    len
}

/// Format a CarPlay multi-touch UDP datagram (`MT <count> <slot> <down> <x> <y> ...`).
pub fn format_mt_datagram(entries: &[(u8, bool, u16, u16)]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(8 + entries.len() * 14);
    let _ = write!(out, "MT {}", entries.len());
    for &(slot, down, x, y) in entries {
        let _ = write!(out, " {} {} {} {}", slot, u8::from(down), x, y);
    }
    Some(out)
}

/// Monotonic microsecond clock unwrapper for LVDS/VIP hardware touch timestamps (`inp.ts_ms`).
///
/// Preserves true 100 Hz (`10 ms`) hardware spacing when multiple touch samples are drained in a
/// single 60 Hz compositor frame, handles `u32` wraparound (`~49.7 days`) and `mzdd` clock resets
/// safely, and falls back monotonically to `fallback_now_ms` when `hw_ts_ms == 0`.
#[derive(Debug, Clone, Default)]
pub struct TouchTimestampClock {
    last_hw_ts_ms: Option<u32>,
    last_fallback_ms: Option<u64>,
    last_us: u64,
}

impl TouchTimestampClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resolve_us(&mut self, hw_ts_ms: u32, fallback_now_ms: u64) -> u64 {
        if hw_ts_ms != 0 {
            self.last_fallback_ms = None;
            let hw_us = u64::from(hw_ts_ms).saturating_mul(1_000);
            let next_us = match self.last_hw_ts_ms {
                None => hw_us.max(self.last_us),
                Some(prev_ms) => {
                    let delta_ms = hw_ts_ms.wrapping_sub(prev_ms);
                    if delta_ms < (1u32 << 31) {
                        self.last_us
                            .saturating_add(u64::from(delta_ms).saturating_mul(1_000))
                    } else {
                        // Out-of-order jitter or Layer-1 clock reset: preserve monotonic floor.
                        self.last_us
                    }
                }
            };
            self.last_hw_ts_ms = Some(hw_ts_ms);
            self.last_us = next_us;
            next_us
        } else {
            self.last_hw_ts_ms = None;
            let fb_us = fallback_now_ms.saturating_mul(1_000);
            let next_us = match self.last_fallback_ms {
                None => fb_us.max(self.last_us),
                Some(prev_fb) => {
                    let delta_ms = fallback_now_ms.saturating_sub(prev_fb);
                    self.last_us
                        .saturating_add(delta_ms.saturating_mul(1_000))
                        .max(fb_us)
                }
            };
            self.last_fallback_ms = Some(fallback_now_ms);
            self.last_us = next_us;
            next_us
        }
    }
}

/// Stateful 4-slot touch tracker & CarPlay HID / native Kodo UI router.
#[derive(Debug, Clone)]
pub struct MultiTouchRouter {
    slots: [TouchSlot; MAX_TOUCH_SLOTS],
    last_sent: [TouchSlot; MAX_TOUCH_SLOTS],
    last_sent_valid: [bool; MAX_TOUCH_SLOTS],
    slot_last_send_us: [u64; MAX_TOUCH_SLOTS],
    last_ui_slot0: Option<(bool, u16, u16)>,
    has_sent: bool,
    wake_swallowing: bool,
    gesture_multitouch: bool,
}

impl Default for MultiTouchRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiTouchRouter {
    pub fn new() -> Self {
        Self {
            slots: [TouchSlot::default(); MAX_TOUCH_SLOTS],
            last_sent: [TouchSlot::default(); MAX_TOUCH_SLOTS],
            last_sent_valid: [false; MAX_TOUCH_SLOTS],
            slot_last_send_us: [0; MAX_TOUCH_SLOTS],
            last_ui_slot0: None,
            has_sent: false,
            wake_swallowing: false,
            gesture_multitouch: false,
        }
    }

    pub fn any_down(&self) -> bool {
        self.slots.iter().any(|s| s.down)
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Release all currently-down touch contacts for CarPlay HID (`"T 0 x y"` or
    /// `"MT <n> <slot> 0 <x> <y> ..."`) and reset the router cleanly.
    ///
    /// Called whenever live CarPlay focus ends while a finger is still touching the display so
    /// `cprxd` never retains a stuck contact. Returns `None` if no contact is down or if the
    /// active gesture was wake-swallowed / never transmitted to CarPlay.
    pub fn release_all_for_carplay(&mut self) -> Option<String> {
        if !self.any_down() {
            self.reset();
            return None;
        }
        let pkt = if self.wake_swallowing || !self.has_sent {
            None
        } else {
            let mut next = self.slots;
            for slot in &mut next {
                slot.down = false;
            }
            self.format_carplay_packet(&next, false)
        };
        self.reset();
        pkt
    }

    /// Process one complete valid LVDS UART1 touch poll frame (0..=4 simultaneous contacts).
    pub fn process_lvds_frame(
        &mut self,
        events: &[MzdInputEvent],
        now_us: u64,
        carplay_live: bool,
        sleeping_now: bool,
    ) -> TouchFrameOutput {
        let mut next = self.slots;
        let mut seen = [false; MAX_TOUCH_SLOTS];
        let mut explicit_phase: [Option<InputPhase>; MAX_TOUCH_SLOTS] = [None; MAX_TOUCH_SLOTS];

        for ev in events {
            if ev.kind == InputKind::Touch as u8
                && let Ok(phase) = InputPhase::try_from(ev.phase)
            {
                let s = usize::from(ev.code);
                if s >= MAX_TOUCH_SLOTS {
                    continue;
                }
                let cx = (ev.x.max(0) as u16).min(TOUCH_MAX_X);
                let cy = (ev.y.max(0) as u16).min(TOUCH_MAX_Y);
                let down = matches!(phase, InputPhase::Down | InputPhase::Move);
                next[s] = TouchSlot { down, x: cx, y: cy };
                seen[s] = true;
                explicit_phase[s] = Some(phase);
            }
        }

        // Any previously-down slot omitted from a valid frame is an implicit finger lift.
        for s in 0..MAX_TOUCH_SLOTS {
            if self.slots[s].down && !seen[s] {
                next[s].down = false;
            }
        }

        self.apply_next_slots(next, explicit_phase, now_us, carplay_live, sleeping_now)
    }

    /// Process a multi-slot batch sharing one hardware `ts_ms` from `mzdd`'s `LvdsTouchTracker`
    /// (preserving unseen slots, since `mzdd` already emits explicit `InputPhase::Up` for lifted
    /// fingers and single-slot sources only transmit changed slots).
    ///
    /// Guarantees atomic `"MT <n> ..."` multi-touch packets with zero dropped slot-1 moves during
    /// 2-finger pinch/zoom!
    pub fn process_touch_batch(
        &mut self,
        events: &[MzdInputEvent],
        now_us: u64,
        carplay_live: bool,
        sleeping_now: bool,
    ) -> TouchFrameOutput {
        if events.is_empty() {
            return TouchFrameOutput::default();
        }
        let mut next = self.slots;
        let mut explicit_phase: [Option<InputPhase>; MAX_TOUCH_SLOTS] = [None; MAX_TOUCH_SLOTS];
        let mut any_valid = false;

        for ev in events {
            if ev.kind == InputKind::Touch as u8
                && let Ok(phase) = InputPhase::try_from(ev.phase)
            {
                let s = usize::from(ev.code);
                if s >= MAX_TOUCH_SLOTS {
                    continue;
                }
                let cx = (ev.x.max(0) as u16).min(TOUCH_MAX_X);
                let cy = (ev.y.max(0) as u16).min(TOUCH_MAX_Y);
                let down = matches!(phase, InputPhase::Down | InputPhase::Move);
                next[s] = TouchSlot { down, x: cx, y: cy };
                explicit_phase[s] = Some(phase);
                any_valid = true;
            }
        }
        if !any_valid {
            return TouchFrameOutput::default();
        }
        self.apply_next_slots(next, explicit_phase, now_us, carplay_live, sleeping_now)
    }

    /// Process a single-slot touch update (e.g. from VIP SPI or UDP `glctl touch`), preserving
    /// any other currently active slots for multi-touch testing & routing.
    pub fn process_single_slot(
        &mut self,
        touch: SingleSlotTouch,
        now_us: u64,
        carplay_live: bool,
        sleeping_now: bool,
    ) -> TouchFrameOutput {
        let s = usize::from(touch.slot);
        if s >= MAX_TOUCH_SLOTS {
            return TouchFrameOutput::default();
        }
        let mut next = self.slots;
        let cx = touch.x.min(TOUCH_MAX_X);
        let cy = touch.y.min(TOUCH_MAX_Y);
        next[s] = TouchSlot {
            down: touch.down,
            x: cx,
            y: cy,
        };
        let mut explicit_phase = [None; MAX_TOUCH_SLOTS];
        explicit_phase[s] = Some(if touch.down {
            if self.slots[s].down {
                InputPhase::Move
            } else {
                InputPhase::Down
            }
        } else {
            InputPhase::Up
        });
        self.apply_next_slots(next, explicit_phase, now_us, carplay_live, sleeping_now)
    }

    fn apply_next_slots(
        &mut self,
        next: [TouchSlot; MAX_TOUCH_SLOTS],
        explicit_phase: [Option<InputPhase>; MAX_TOUCH_SLOTS],
        now_us: u64,
        carplay_live: bool,
        sleeping_now: bool,
    ) -> TouchFrameOutput {
        let mut out = TouchFrameOutput::default();
        let any_prev_down = self.slots.iter().any(|s| s.down);
        let any_now_down = next.iter().any(|s| s.down);

        if !any_prev_down && !any_now_down {
            self.wake_swallowing = false;
            self.gesture_multitouch = false;
            return out;
        }

        if !any_prev_down && any_now_down && sleeping_now {
            self.wake_swallowing = true;
        }

        let active_count = next.iter().filter(|s| s.down).count();
        if active_count >= 2 || next[1..].iter().any(|s| s.down) {
            self.gesture_multitouch = true;
        }

        let mut any_edge = false;
        let mut any_lifting = false;
        let mut any_moved_since_sent = false;
        let mut any_active_moved_since_sent = false;
        let mut any_active_move_pace_ready = false;
        let mut active_moved_slots = [false; MAX_TOUCH_SLOTS];

        for s in 0..MAX_TOUCH_SLOTS {
            let prev = self.slots[s];
            let cur = next[s];
            if !prev.down && !cur.down {
                continue;
            }
            let edge = prev.down != cur.down;
            if edge {
                any_edge = true;
                if prev.down && !cur.down {
                    any_lifting = true;
                }
                out.edges.push(TouchEdgeLog {
                    slot: s as u8,
                    down: cur.down,
                    x: cur.x,
                    y: cur.y,
                });
            }
            let phase_code = if cur.down && !prev.down {
                0
            } else if !cur.down && prev.down {
                2
            } else {
                match explicit_phase[s] {
                    Some(InputPhase::Down) => 0,
                    Some(InputPhase::Move) | None => 1,
                    Some(InputPhase::Up) => 2,
                    Some(InputPhase::Cancel) => 3,
                }
            };
            out.raw_reports.push(TouchRawReport {
                slot: s as u8,
                phase: phase_code,
                x: cur.x,
                y: cur.y,
            });

            let pos_changed = !self.last_sent_valid[s]
                || cur.x != self.last_sent[s].x
                || cur.y != self.last_sent[s].y;
            if pos_changed {
                any_moved_since_sent = true;
                if cur.down {
                    any_active_moved_since_sent = true;
                    active_moved_slots[s] = true;
                    if !self.last_sent_valid[s]
                        || now_us.saturating_sub(self.slot_last_send_us[s]) >= TOUCH_MOVE_PACE_US
                    {
                        any_active_move_pace_ready = true;
                    }
                }
            }
        }

        let carplay_route = carplay_live && !sleeping_now && !self.wake_swallowing;
        if carplay_route {
            // Flush unsent final move coordinate immediately before finger lift so iOS gets
            // true release velocity during fast flicks / pinches.
            if any_lifting && any_moved_since_sent {
                out.pre_up_hid = self.format_carplay_packet(&next, true);
            }

            if any_edge
                || (any_active_moved_since_sent && (!self.has_sent || any_active_move_pace_ready))
            {
                out.primary_hid = self.format_carplay_packet(&next, false);
                self.last_sent = next;
                for s in 0..MAX_TOUCH_SLOTS {
                    let edge_s = self.slots[s].down != next[s].down;
                    self.last_sent_valid[s] = next[s].down;
                    if edge_s || active_moved_slots[s] {
                        self.slot_last_send_us[s] = now_us;
                    }
                }
                self.has_sent = true;
            } else if any_active_moved_since_sent {
                out.hid_move_held = true;
            }
        } else {
            // Native Kodo UI consumes primary slot 0 (edge or coordinate move).
            let s0 = next[0];
            let s0_prev = self.slots[0];
            if s0.down || s0_prev.down {
                let candidate = (s0.down, s0.x, s0.y);
                if s0.down != s0_prev.down || self.last_ui_slot0 != Some(candidate) {
                    out.native_ui_touch = Some((0, s0.down, s0.x, s0.y));
                    self.last_ui_slot0 = if s0.down { Some(candidate) } else { None };
                }
            }
        }

        self.slots = next;
        if !any_now_down {
            self.wake_swallowing = false;
            self.gesture_multitouch = false;
            self.last_sent = [TouchSlot::default(); MAX_TOUCH_SLOTS];
            self.last_sent_valid = [false; MAX_TOUCH_SLOTS];
            self.slot_last_send_us = [0; MAX_TOUCH_SLOTS];
            self.last_ui_slot0 = None;
            self.has_sent = false;
        }
        out
    }

    fn format_carplay_packet(
        &self,
        next: &[TouchSlot; MAX_TOUCH_SLOTS],
        force_lifting_down: bool,
    ) -> Option<String> {
        if !self.gesture_multitouch {
            let s0 = next[0];
            let down = if force_lifting_down { true } else { s0.down };
            return Some(format!("T {} {} {}", u8::from(down), s0.x, s0.y));
        }

        let mut entries = [(0u8, false, 0u16, 0u16); MAX_TOUCH_SLOTS];
        let mut n = 0usize;
        for s in 0..MAX_TOUCH_SLOTS {
            let was = self.slots[s].down;
            let now = next[s].down;
            if was || now {
                let down = if force_lifting_down { was || now } else { now };
                entries[n] = (s as u8, down, next[s].x, next[s].y);
                n += 1;
            }
        }
        format_mt_datagram(&entries[..n])
    }
}

#[cfg(test)]
mod tests;
