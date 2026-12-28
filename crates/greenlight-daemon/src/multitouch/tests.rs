// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for multi-touch slot state machine, timestamp unwrapping, and CarPlay HID formatting.

use super::*;

fn touch(slot: u8, x: u16, y: u16, phase: InputPhase) -> MzdInputEvent {
    MzdInputEvent::touch(0, slot, phase, x as i16, y as i16, 1)
}

#[test]
fn single_finger_stays_backward_compatible_with_t_datagrams_and_pre_up_flush() {
    let mut r = MultiTouchRouter::new();

    // Down -> immediate T 1
    let o1 = r.process_lvds_frame(&[touch(0, 120, 200, InputPhase::Down)], 10_000, true, false);
    assert_eq!(o1.primary_hid.as_deref(), Some("T 1 120 200"));
    assert_eq!(o1.pre_up_hid, None);

    // Jittered 50 Hz LVDS move at +10 ms (< old 14.5 ms gate!) MUST forward immediately
    // into carplay-rx v3.8.0's 60 Hz PWL-EMA resampler (zero dropped LVDS samples!).
    let o_jitter =
        r.process_lvds_frame(&[touch(0, 150, 205, InputPhase::Move)], 20_000, true, false);
    assert_eq!(o_jitter.primary_hid.as_deref(), Some("T 1 150 205"));
    assert!(!o_jitter.hid_move_held);

    // Sub-4 ms burst move (+2 ms) -> held (coalesced)
    let o2 = r.process_lvds_frame(&[touch(0, 180, 210, InputPhase::Move)], 22_000, true, false);
    assert_eq!(o2.primary_hid, None);
    assert!(o2.hid_move_held);

    // Implicit lift (empty frame) -> flushes unsent move (180, 210) BEFORE T 0!
    let o3 = r.process_lvds_frame(&[], 23_000, true, false);
    assert_eq!(o3.pre_up_hid.as_deref(), Some("T 1 180 210"));
    assert_eq!(o3.primary_hid.as_deref(), Some("T 0 180 210"));
    assert!(!r.any_down());
}

#[test]
fn two_finger_pinch_emits_mt_down_move_up_and_handles_implicit_lift() {
    let mut r = MultiTouchRouter::new();

    // Finger 0 touches down
    let o1 = r.process_lvds_frame(&[touch(0, 300, 240, InputPhase::Down)], 0, true, false);
    assert_eq!(o1.primary_hid.as_deref(), Some("T 1 300 240"));

    // Finger 1 joins -> immediate MT 2 packet (zero pacing wait on edge!)
    let o2 = r.process_lvds_frame(
        &[
            touch(0, 300, 240, InputPhase::Move),
            touch(1, 500, 240, InputPhase::Down),
        ],
        5_000,
        true,
        false,
    );
    assert_eq!(
        o2.primary_hid.as_deref(),
        Some("MT 2 0 1 300 240 1 1 500 240")
    );

    // Spread fingers after 15 ms -> paced MT 2 move
    let o3 = r.process_lvds_frame(
        &[
            touch(0, 240, 240, InputPhase::Move),
            touch(1, 560, 240, InputPhase::Move),
        ],
        20_000,
        true,
        false,
    );
    assert_eq!(
        o3.primary_hid.as_deref(),
        Some("MT 2 0 1 240 240 1 1 560 240")
    );

    // Finger 1 implicitly lifts (disappears from frame while finger 0 stays down!)
    let o4 = r.process_lvds_frame(&[touch(0, 240, 240, InputPhase::Move)], 25_000, true, false);
    assert_eq!(
        o4.primary_hid.as_deref(),
        Some("MT 2 0 1 240 240 1 0 560 240")
    );

    // Finger 0 lifts -> clean MT 1 release and gesture resets back to single-touch ready
    let o5 = r.process_lvds_frame(&[], 30_000, true, false);
    assert_eq!(o5.primary_hid.as_deref(), Some("MT 1 0 0 240 240"));
    assert!(!r.any_down());

    // Next fresh single-finger tap uses T again
    let o6 = r.process_lvds_frame(&[touch(0, 400, 240, InputPhase::Down)], 50_000, true, false);
    assert_eq!(o6.primary_hid.as_deref(), Some("T 1 400 240"));
}

#[test]
fn sleeping_screen_swallows_entire_multitouch_wake_gesture_without_leaking_to_carplay() {
    let mut r = MultiTouchRouter::new();
    let o1 = r.process_lvds_frame(
        &[
            touch(0, 200, 200, InputPhase::Down),
            touch(1, 600, 200, InputPhase::Down),
        ],
        1_000,
        true,
        true,
    );
    assert_eq!(o1.primary_hid, None);
    assert_eq!(o1.native_ui_touch, Some((0, true, 200, 200)));

    // Even after screen wakes mid-gesture, still swallowed until all fingers lift!
    let o2 = r.process_lvds_frame(
        &[
            touch(0, 210, 200, InputPhase::Move),
            touch(1, 590, 200, InputPhase::Move),
        ],
        20_000,
        true,
        false,
    );
    assert_eq!(o2.primary_hid, None);

    // Lift all -> clears wake_swallowing
    let o3 = r.process_lvds_frame(&[], 40_000, true, false);
    assert_eq!(o3.primary_hid, None);
    assert_eq!(o3.native_ui_touch, Some((0, false, 210, 200)));

    // Subsequent tap routes cleanly to CarPlay
    let o4 = r.process_lvds_frame(&[touch(0, 400, 240, InputPhase::Down)], 60_000, true, false);
    assert_eq!(o4.primary_hid.as_deref(), Some("T 1 400 240"));
}

#[test]
fn touch_timestamp_clock_preserves_10ms_same_frame_spacing_wrap_reset_and_fallback() {
    let mut clk = TouchTimestampClock::new();

    // 100 Hz hardware timestamps drained in a single 60 Hz frame (`fallback_now_ms = 5_000`)
    // preserve true 10 ms spacing!
    assert_eq!(clk.resolve_us(1_000, 5_000), 1_000_000);
    assert_eq!(clk.resolve_us(1_010, 5_000), 1_010_000);
    assert_eq!(clk.resolve_us(1_020, 5_000), 1_020_000);
    assert_eq!(clk.resolve_us(1_030, 5_000), 1_030_000);

    // u32::MAX -> wraparound across 49.7 days stays strictly monotonic and preserves delta!
    let mut wrap_clk = TouchTimestampClock::new();
    let before_wrap = wrap_clk.resolve_us(u32::MAX - 5, 100);
    let after_wrap = wrap_clk.resolve_us(5, 100);
    assert_eq!(after_wrap - before_wrap, 11_000);

    // Layer-1 clock reset (e.g. daemon restart) preserves monotonic floor and re-anchors!
    let mut rst_clk = TouchTimestampClock::new();
    let t_hi = rst_clk.resolve_us(500_000, 100);
    let t_rst = rst_clk.resolve_us(10, 100);
    assert_eq!(t_rst, t_hi);
    let t_next = rst_clk.resolve_us(20, 100);
    assert_eq!(t_next - t_rst, 10_000);

    // Fallback (`hw_ts_ms == 0`) advances monotonically even if fallback_now_ms < prior hw clock!
    let fb1 = rst_clk.resolve_us(0, 50);
    let fb2 = rst_clk.resolve_us(0, 66);
    assert!(fb1 >= t_next);
    assert_eq!(fb2 - fb1, 16_000);
}

#[test]
fn release_all_for_carplay_emits_clean_single_and_multitouch_lifts_and_respects_wake_swallow() {
    let mut r = MultiTouchRouter::new();
    assert_eq!(r.release_all_for_carplay(), None);

    // Single-finger contact down -> clean `"T 0 x y"` lift + reset
    let o1 = r.process_single_slot(
        SingleSlotTouch {
            slot: 0,
            down: true,
            x: 320,
            y: 210,
        },
        10_000,
        true,
        false,
    );
    assert_eq!(o1.primary_hid.as_deref(), Some("T 1 320 210"));
    assert!(r.any_down());
    assert_eq!(r.release_all_for_carplay().as_deref(), Some("T 0 320 210"));
    assert!(!r.any_down());
    assert_eq!(r.release_all_for_carplay(), None);

    // Two-finger pinch down -> clean `"MT 2 ..."` lift for both slots + reset
    let _ = r.process_single_slot(
        SingleSlotTouch {
            slot: 0,
            down: true,
            x: 240,
            y: 240,
        },
        20_000,
        true,
        false,
    );
    let _ = r.process_single_slot(
        SingleSlotTouch {
            slot: 1,
            down: true,
            x: 560,
            y: 240,
        },
        25_000,
        true,
        false,
    );
    assert!(r.any_down());
    assert_eq!(
        r.release_all_for_carplay().as_deref(),
        Some("MT 2 0 0 240 240 1 0 560 240")
    );
    assert!(!r.any_down());

    // Wake-swallowed contact never transmitted to CarPlay -> returns None (no bogus lift)
    let _ = r.process_single_slot(
        SingleSlotTouch {
            slot: 0,
            down: true,
            x: 100,
            y: 100,
        },
        30_000,
        true,
        true,
    );
    assert!(r.any_down());
    assert_eq!(r.release_all_for_carplay(), None);
    assert!(!r.any_down());
}

#[test]
fn wave8_same_ts_touch_batch_and_split_wake_pinch_never_drops_slot1() {
    use mzd_protocol::CarKey;

    // 1. same_ts_touch_batch_len groups distinct slots sharing non-zero ts_ms & flags,
    //    never merges ts_ms==0, duplicate slots, differing flags, or non-touch events.
    let s0_100 = MzdInputEvent::touch(100, 0, InputPhase::Down, 300, 240, 1);
    let s1_100 = MzdInputEvent::touch(100, 1, InputPhase::Down, 500, 240, 2);
    let s0_100_up = MzdInputEvent::touch(100, 0, InputPhase::Up, 300, 240, 3);
    let btn_100 = MzdInputEvent::button(100, CarKey::Home, true, 4);
    let s0_zero = MzdInputEvent::touch(0, 0, InputPhase::Down, 100, 100, 5);
    let s1_zero = MzdInputEvent::touch(0, 1, InputPhase::Down, 200, 100, 6);

    assert_eq!(same_ts_touch_batch_len(&[s0_100, s1_100, btn_100]), 2);
    assert_eq!(same_ts_touch_batch_len(&[s0_100, s0_100_up]), 1);
    assert_eq!(same_ts_touch_batch_len(&[s0_zero, s1_zero]), 1);
    assert_eq!(same_ts_touch_batch_len(&[btn_100, s0_100]), 1);

    // 2. Coalesced same-ts batch emits ONE atomic MT 2 packet cleanly!
    let mut r = MultiTouchRouter::new();
    let o1 = r.process_touch_batch(&[s0_100, s1_100], 100_000, true, false);
    assert_eq!(
        o1.primary_hid.as_deref(),
        Some("MT 2 0 1 300 240 1 1 500 240")
    );

    let s0_110 = MzdInputEvent::touch(110, 0, InputPhase::Move, 250, 240, 7);
    let s1_110 = MzdInputEvent::touch(110, 1, InputPhase::Move, 550, 240, 8);
    let o2 = r.process_touch_batch(&[s0_110, s1_110], 110_000, true, false);
    assert_eq!(
        o2.primary_hid.as_deref(),
        Some("MT 2 0 1 250 240 1 1 550 240")
    );

    // 3. Split-wake arrival of slot 0 then slot 1 at IDENTICAL ts_ms (120 ms): per-slot
    //    pacing ensures slot 1 is NEVER dropped by slot 0 updating a global timestamp!
    let s0_120 = MzdInputEvent::touch(120, 0, InputPhase::Move, 220, 240, 9);
    let s1_120 = MzdInputEvent::touch(120, 1, InputPhase::Move, 580, 240, 10);
    let o3a = r.process_touch_batch(&[s0_120], 120_000, true, false);
    assert_eq!(
        o3a.primary_hid.as_deref(),
        Some("MT 2 0 1 220 240 1 1 550 240")
    );
    let o3b = r.process_touch_batch(&[s1_120], 120_000, true, false);
    assert_eq!(
        o3b.primary_hid.as_deref(),
        Some("MT 2 0 1 220 240 1 1 580 240"),
        "slot 1 arriving at identical ts_ms after slot 0 MUST NOT be dropped by move pacer"
    );
    assert!(!o3b.hid_move_held);

    // 4. Explicit Up on slot 1 preserves slot 0 down, then explicit Up on slot 0 lifts cleanly.
    let s1_130_up = MzdInputEvent::touch(130, 1, InputPhase::Up, 580, 240, 11);
    let o4 = r.process_touch_batch(&[s1_130_up], 130_000, true, false);
    assert_eq!(
        o4.primary_hid.as_deref(),
        Some("MT 2 0 1 220 240 1 0 580 240")
    );
    assert!(r.any_down());
    let s0_140_up = MzdInputEvent::touch(140, 0, InputPhase::Up, 220, 240, 12);
    let o5 = r.process_touch_batch(&[s0_140_up], 140_000, true, false);
    assert_eq!(o5.primary_hid.as_deref(), Some("MT 1 0 0 220 240"));
    assert!(!r.any_down());
}
