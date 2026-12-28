// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for monotonic log timestamps and FPS trackers.

use super::*;

#[test]
fn monotonic_prefix_formats_seconds_and_millis_cleanly() {
    assert_eq!(format_mono_prefix(0), "[0.000]");
    assert_eq!(format_mono_prefix(42), "[0.042]");
    assert_eq!(format_mono_prefix(1_058_307), "[1058.307]");
    assert_eq!(
        format_mono_line(12_005, "UI_FPS: 60.0 fps"),
        "[12.005] UI_FPS: 60.0 fps"
    );
}

fn record_steady_frames(
    t: &mut UiFpsLogTracker,
    count: usize,
    render_us: u64,
    gpu_us: u64,
    frame_us: u64,
) {
    for _ in 0..count {
        t.record_frame(render_us, gpu_us, frame_us, false, false, false);
    }
}

fn assert_initial_5s_boot_report(t: &mut UiFpsLogTracker) {
    for sec in 1..=5 {
        record_steady_frames(t, 60, 450, 1_200, 1_650);
        let r = t.evaluate(sec * 1_000);
        if sec < 5 {
            assert!(r.is_none());
        } else {
            let rep = r.expect("initial 5s boot health report must emit once");
            assert!(!rep.anomaly);
            assert!((rep.fps - 60.0).abs() < 0.2);
            assert_eq!(rep.avg_render_us, 450);
            assert_eq!(rep.max_frame_us, 1_650);
            assert_eq!(rep.transition_max_us, 0);
            assert_eq!(rep.kawase_runs, 0);
        }
    }
}

fn assert_30s_healthy_summary(t: &mut UiFpsLogTracker) {
    for sec in 6..=34 {
        record_steady_frames(t, 60, 500, 1_200, 1_700);
        assert!(
            t.evaluate(sec * 1_000).is_none(),
            "healthy 60 fps should not log at {sec}s"
        );
    }
    for i in 0..60 {
        t.record_frame(500, 1_200, 1_700, i == 0, false, false);
    }
    let rep = t
        .evaluate(35_000)
        .expect("30s healthy summary must emit at 35s");
    assert!(!rep.anomaly);
    assert!((rep.fps - 60.0).abs() < 0.2);
    assert_eq!(rep.avg_render_us, 500);
    assert_eq!(rep.avg_gpu_us, 1_200);
    assert_eq!(rep.max_frame_us, 1_700);
    assert_eq!(rep.transition_max_us, 0);
    assert_eq!(rep.kawase_runs, 1);
    assert_eq!(rep.missed_vsync, 0);
}

#[test]
fn ui_fps_tracker_logs_every_30s_when_healthy_and_immediately_on_anomaly() {
    let mut t = UiFpsLogTracker::new(0);
    assert_initial_5s_boot_report(&mut t);
    assert_30s_healthy_summary(&mut t);

    // Immediate anomaly on missed_vsync after 1 s (tracks transition max frame latency too)!
    record_steady_frames(&mut t, 59, 400, 1_300, 1_700);
    t.record_frame(6_400, 19_000, 25_400, true, true, true);
    let anom = t
        .evaluate(36_000)
        .expect("missed_vsync must trigger immediate anomaly report");
    assert!(anom.anomaly);
    assert_eq!(anom.avg_render_us, 500);
    assert_eq!(anom.max_frame_us, 25_400);
    assert_eq!(anom.transition_max_us, 25_400);
    assert_eq!(anom.kawase_runs, 1);
    assert_eq!(anom.missed_vsync, 1);

    // Immediate anomaly on fps < 58.0 over 5 s check window!
    record_steady_frames(&mut t, 250, 700, 2_000, 2_700);
    let low_fps = t
        .evaluate(41_000)
        .expect("fps < 58.0 must trigger immediate anomaly report");
    assert!(low_fps.anomaly);
    assert!(low_fps.fps < 58.0);
    assert_eq!(low_fps.max_frame_us, 2_700);
    assert_eq!(low_fps.transition_max_us, 0);
}

#[test]
fn wave14_carplay_video_fps_tracker_honest_cadence_percentiles_drops_and_gap_reset() {
    let mut tr = CarPlayVideoFpsTracker::new(1_000_000);
    // Inactive with zero frames -> None (no CarPlay suffix printed on Home/Settings)
    assert!(tr.take_report(6_000_000, false).is_none());

    // 5-second window with 100 unique frames (~20 fps, 50 ms nominal gaps) + 1 real 120 ms stall + 2 drops
    let mut now_us = 6_000_000u64;
    tr.record_present(now_us);
    for i in 1..100u32 {
        if i == 10 || i == 20 {
            tr.record_arrival(true);
        } else {
            tr.record_arrival(false);
        }
        now_us += if i == 50 { 120_000 } else { 50_000 };
        tr.record_present(now_us);
    }
    let rep = tr
        .take_report(11_000_000, true)
        .expect("live CarPlay window must emit honest video FPS report");
    assert_eq!(rep.vid_frames, 100);
    assert!((rep.vid_fps - 20.0).abs() < 0.1);
    assert_eq!(rep.dropped, 2);
    assert!((rep.gap_p50_ms - 50.0).abs() < 0.1);
    assert!((rep.gap_p95_ms - 50.0).abs() < 0.1);
    assert!((rep.gap_p99_ms - 120.0).abs() < 0.1);
    assert!((rep.gap_max_ms - 120.0).abs() < 0.1);
    let suffix = rep.format_log_suffix();
    assert!(suffix.contains("cp_vid_fps=20.0"));
    assert!(suffix.contains("cp_vid_frames=100"));
    assert!(suffix.contains("cp_dropped=2"));
    assert!(suffix.contains("cp_gap_max=120.0"));

    // Visiting Settings for 30 s (`reset_stream_gap()`) MUST NOT pollute `cp_gap_max` on return!
    tr.reset_stream_gap();
    let ret_us = 41_000_000u64;
    tr.record_present(ret_us);
    tr.record_present(ret_us + 16_667);
    let rep2 = tr.take_report(42_000_000, true).unwrap();
    assert_eq!(rep2.vid_frames, 2);
    assert!(
        rep2.gap_max_ms < 20.0,
        "30 s Settings detour must not leak into cp_gap_max (got {} ms)",
        rep2.gap_max_ms
    );
}

#[test]
fn wave16b_demand_driven_vfr_window_suppresses_low_fps_false_anomaly_while_preserving_missed_vsync()
{
    let mut t = UiFpsLogTracker::new(0);
    // Prime initial report so subsequent healthy windows roll into 30 s summaries.
    for _ in 0..300 {
        t.record_frame(500, 1_500, 2_000, false, false, false);
    }
    let first = t.evaluate(5_000).expect("initial report");
    assert!(!first.anomaly);

    // 6 consecutive 5 s VFR CarPlay windows (15 flips / 5 s = 3.0 fps each) with demand mode
    // active MUST NOT false-trigger `anomaly=1` and must emit a healthy 30 s summary!
    for step in 1..=6u64 {
        for _ in 0..15 {
            let sample = FrameMetricsSample {
                render_us: 1_200,
                gpu_wait_us: 8_500,
                frame_us: 9_700,
                kawase_ran: false,
                missed_vsync: false,
                in_transition: false,
                cadence: FrameCadence::DemandDriven,
            };
            t.record_frame_sample(sample);
        }
        t.note_demand_idle();
        let res = t.evaluate(5_000 + step * 5_000);
        if step < 6 {
            assert!(
                res.is_none(),
                "VFR demand-driven CarPlay window {step} must not false-trigger anomaly"
            );
        } else {
            let sum = res.expect("30 s healthy demand-driven summary");
            assert!(!sum.anomaly);
            assert_eq!(sum.missed_vsync, 0);
            assert!(sum.fps < 10.0);
        }
    }

    // Genuine `missed_vsync > 0` during demand-driven mode STILL fires immediate anomaly!
    t.record_frame_sample(FrameMetricsSample {
        render_us: 18_000,
        gpu_wait_us: 40_000,
        frame_us: 58_000,
        kawase_ran: false,
        missed_vsync: true,
        in_transition: false,
        cadence: FrameCadence::DemandDriven,
    });
    let stall = t
        .evaluate(36_000)
        .expect("real missed_vsync in demand mode must trigger immediate anomaly");
    assert!(stall.anomaly);
    assert_eq!(stall.missed_vsync, 1);

    // Returning to non-demand 60 Hz UI enforces strict < 58.0 fps anomaly gate!
    for _ in 0..200 {
        t.record_frame(800, 2_000, 2_800, false, false, false);
    }
    let non_demand_drop = t
        .evaluate(41_000)
        .expect("non-demand < 58 fps must still trigger anomaly");
    assert!(non_demand_drop.anomaly);
}

#[test]
fn wave16b_carplay_video_tracker_records_demand_flips_and_rx_to_flip_vsync_latency() {
    let mut tr = CarPlayVideoFpsTracker::new(1_000_000);
    tr.record_demand_present(1_016_667, Some(1_400), Some(9_000), false);
    tr.record_demand_present(1_033_334, Some(1_600), Some(11_000), true);
    let rep = tr.take_report(2_000_000, true).expect("demand report");
    assert_eq!(rep.vid_frames, 2);
    assert_eq!(rep.demand_flips, 2);
    assert_eq!(rep.direct_flips, 1);
    assert_eq!(rep.present_to_flip_avg_us, 1_500);
    assert!((rep.present_to_vsync_avg_ms - 10.0).abs() < 0.05);
    let suffix = rep.format_log_suffix();
    assert!(suffix.contains("cp_demand_flips=2"));
    assert!(suffix.contains("cp_direct_flips=1"));
    assert!(suffix.contains("cp_present_to_flip_us=1500"));
    assert!(suffix.contains("cp_present_to_vsync_ms=10.0"));

    // Subsequent non-demand window resets demand counters cleanly.
    tr.record_present(3_000_000);
    let rep2 = tr.take_report(4_000_000, true).unwrap();
    assert_eq!(rep2.demand_flips, 0);
    assert_eq!(rep2.direct_flips, 0);
    assert!(!rep2.format_log_suffix().contains("cp_demand_flips="));
    assert!(!rep2.format_log_suffix().contains("cp_direct_flips="));
}
