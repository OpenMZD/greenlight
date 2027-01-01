use super::*;

#[test]
fn reverse_fmvss_111_0ms_preemption_and_touch_lockout() {
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 2.0);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert_eq!(eng.frame().reverse.w, 0.0);

    // Hardware reverse engages -> rev_w == 1.0 IMMEDIATELY (0ms, zero spring delay, before step()!)
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 2.1);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().prev_screen, Screen::Fm);
    assert_eq!(eng.frame().reverse.w, 1.0);

    // Touch tap MUST NOT dismiss hardware reverse!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 240.0,
        },
        2.2,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 240.0,
        },
        2.25,
    );
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);

    // Back / Home / Nav / Music keys also cannot dismiss active hardware reverse
    for k in [HardKey::Back, HardKey::Home, HardKey::Nav, HardKey::Music] {
        eng.handle_input(KodoInput::KeyPress(k), 2.3);
        assert_eq!(eng.frame().screen, Screen::Reverse);
        assert_eq!(eng.frame().reverse.w, 1.0);
    }

    // Hardware reverse disengages -> immediate screen return to prev_screen (FM) + single seamless 240 ms dissolve!
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 2.5);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::DissolvingToNative
    );
    let _ = step_frames(&mut eng, 20, 1.0 / 60.0, 2.5);
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert_eq!(eng.frame().reverse.w, 0.0);
}

// ============================================================================
// 6. NORMALIZED VOLUME UI RENDERING (`EvtVolumeUi` -> `KodoInput::VolumeUiSync`)
// ============================================================================

#[test]
fn fmvss_111_inhibits_sleep_and_commander_steering_during_hw_reverse() {
    let mut eng = wake_engine();
    let mut t = 1.5;
    let _ = eng.drain_actions().count();

    // Engage hardware Reverse and set real CAN steering angle
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    eng.handle_input(KodoInput::SteeringAngleDeg(-18.5), t);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert!((eng.reverse.steer_deg - (-18.5)).abs() < 1e-4);
    assert!((eng.frame().reverse.steer_deg - (-18.5)).abs() < 0.15);

    // 1. CommanderRotate MUST NOT falsify steer_deg during hardware Reverse
    eng.handle_input(KodoInput::CommanderRotate(3), t);
    eng.handle_input(KodoInput::CommanderRotate(-2), t);
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert!(
        (eng.reverse.steer_deg - (-18.5)).abs() < 1e-4
            && (eng.frame().reverse.steer_deg - (-18.5)).abs() < 0.1,
        "Commander knob must never overwrite vehicle steering angle in hw Reverse"
    );

    // Real CAN SteeringAngleDeg still updates guides normally
    eng.handle_input(KodoInput::SteeringAngleDeg(12.0), t);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    assert!((eng.reverse.steer_deg - 12.0).abs() < 1e-4);
    assert!((eng.frame().reverse.steer_deg - 12.0).abs() < 0.15);

    // 2. WakeSleep { awake: false } MUST be inhibited while hw_reverse_engaged (zero RequestDeepSleep!)
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t);
    t = step_frames(&mut eng, 180, 1.0 / 60.0, t);
    assert!(
        eng.frame().awake,
        "must stay awake while hw Reverse is active"
    );
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert!(
        !eng.drain_actions()
            .any(|a| a == KodoAction::RequestDeepSleep),
        "RequestDeepSleep must never be emitted during live hardware Reverse"
    );

    // 3. Releasing hw Reverse initiates single seamless 240 ms exit dissolve & deferred sleep exhale -> RequestDeepSleep
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::DissolvingToNative,
        "Reverse exit starts single seamless 240 ms cross-dissolve directly into Home"
    );
    assert!(
        !eng.frame().awake,
        "deferred sleep should begin once hw Reverse disengages"
    );
    t = step_frames(&mut eng, 16, 1.0 / 60.0, t);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::Idle,
        "Reverse exit crossfade must complete within 240 ms"
    );
    assert_eq!(eng.frame().reverse.w, 0.0);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::RequestDeepSleep),
        "RequestDeepSleep must fire cleanly once deferred exhale finishes after Reverse"
    );

    // 4. WakeSleep { awake: true } before Reverse exits cancels pending deferred sleep
    eng.handle_input(KodoInput::WakeSleep { awake: true }, t);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t);
    eng.handle_input(KodoInput::WakeSleep { awake: true }, t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert!(eng.frame().awake);

    // 5. Simulated Reverse (non-hardware GoScreen) still permits knob demo + immediate Nav exit
    eng.handle_input(KodoInput::GoScreen(Screen::Reverse), t);
    assert!(!eng.hw_reverse_engaged());
    let before = eng.reverse.steer_deg;
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert!((eng.reverse.steer_deg - (before + 4.0)).abs() < 1e-4);
    eng.handle_input(KodoInput::KeyPress(HardKey::Nav), t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    let _ = t;
    assert_eq!(eng.frame().reverse.w, 0.0);
}

#[test]
fn night_scrim_call_timer_sync_and_live_rds_respect_fmvss111_reverse() {
    let mut eng = KodoEngine::new_live();
    eng.handle_input(KodoInput::SetNightScrim(0.85), 0.1);
    assert!((eng.frame().night_scrim_alpha - 0.85).abs() < 1e-4);

    // FMVSS 111: Hardware Reverse unconditionally forces night_scrim_alpha to 0.0!
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 0.2);
    assert_eq!(eng.frame().night_scrim_alpha, 0.0);

    // Exiting Reverse restores current scrim cleanly
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 0.3);
    assert!((eng.frame().night_scrim_alpha - 0.85).abs() < 1e-4);

    // Authoritative CallTimerSync drives active_call_secs for Kodo (400, 34)
    eng.handle_input(KodoInput::CallTimerSync(Some(125)), 0.4);
    assert_eq!(eng.frame().volume.active_call_secs, Some(125));
    eng.handle_input(KodoInput::CallTimerSync(None), 0.5);
    assert_eq!(eng.frame().volume.active_call_secs, None);

    // Zero-alloc live RDS overlay stores callsign, genre, and radio text cleanly
    eng.set_live_rds(
        91_500,
        Some("WERN-FM"),
        Some("Public"),
        Some("Morning Edition"),
        true,
    );
    let rds = eng.live_rds().unwrap();
    assert_eq!(rds.freq_khz, 91_500);
    assert_eq!(rds.ps.as_str(), "WERN-FM");
    assert_eq!(rds.pty.as_str(), "Public");
    assert_eq!(rds.rt.as_str(), "Morning Edition");
    eng.clear_live_rds();
    assert!(eng.live_rds().is_none());
}

#[test]
fn issue_43_cold_boot_frame0_black_reveal_early_input_and_reverse_t0_snap() {
    // 1. Frame 0 armed: wake stays strictly 0.0 across step() so pure-#000000 fast-path holds
    let mut eng = KodoEngine::new_live();
    eng.arm_cold_boot_reveal();
    assert!(eng.is_cold_boot_reveal_armed());
    assert!(eng.frame().awake);
    assert_eq!(eng.frame().wake, 0.0);
    assert_eq!(eng.frame().wake_text, 0.0);
    let mut t = step_frames(&mut eng, 5, 1.0 / 60.0, 0.0);
    assert_eq!(
        eng.frame().wake,
        0.0,
        "armed cold boot must hold wake=0.0 until released"
    );
    assert_eq!(eng.frame().wake_text, 0.0);

    // 2. begin_cold_boot_reveal(): cohesive 520 ms 4-stage First Breath (zero overshoot)
    eng.begin_cold_boot_reveal();
    assert!(!eng.is_cold_boot_reveal_armed());
    let mut max_wake = 0.0f32;
    let mut wake_at_520ms = 0.0f32;
    for i in 1..=36 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let w = eng.frame().wake;
        max_wake = max_wake.max(w);
        if i == 32 {
            // 32 / 60s = 533 ms (>= 520 ms 4-stage reveal)
            wake_at_520ms = w;
        }
    }
    assert!(
        wake_at_520ms >= 0.999,
        "First Breath 4-stage reveal should reach 1.0 by 520 ms: got {wake_at_520ms}"
    );
    assert!(
        max_wake <= 1.001,
        "First Breath reveal must have zero overshoot: max={max_wake}"
    );

    // 3. Early interactive input during armed cold boot is NEVER swallowed & marks user navigation
    let mut early = KodoEngine::new_live();
    early.arm_cold_boot_reveal();
    early.handle_input(KodoInput::CommanderRotate(1), 0.02);
    assert!(!early.is_cold_boot_reveal_armed());
    assert_eq!(early.frame().home_idx, HOME_STOP_FM);
    // Subsequent First-IDR CarPlay attach MUST NOT hijack because user already navigated!
    early.handle_input(KodoInput::CarPlayConnected(true), 0.04);
    assert_eq!(early.frame().screen, Screen::Home);
    assert_eq!(early.frame().home_idx, HOME_STOP_FM);

    // 4. FMVSS 111 Reverse at t=0 (and mid-reveal) snaps wake=1.0 & rev_w=1.0 at 0 ms!
    let mut rev_t0 = KodoEngine::new_live();
    rev_t0.arm_cold_boot_reveal();
    assert_eq!(rev_t0.frame().wake, 0.0);
    rev_t0.handle_input(KodoInput::ReverseChanged { engaged: true }, 0.01);
    assert!(!rev_t0.is_cold_boot_reveal_armed());
    assert_eq!(rev_t0.frame().screen, Screen::Reverse);
    assert_eq!(rev_t0.frame().reverse.w, 1.0);
    assert_eq!(rev_t0.frame().wake, 1.0);
    assert_eq!(rev_t0.frame().wake_text, 1.0);

    // arm_cold_boot_reveal() is a strict no-op while hardware Reverse is engaged!
    rev_t0.arm_cold_boot_reveal();
    assert!(!rev_t0.is_cold_boot_reveal_armed());
    assert_eq!(rev_t0.frame().wake, 1.0);
    assert_eq!(rev_t0.frame().reverse.w, 1.0);

    // Mid-reveal Reverse snap (e.g. wake=0.35 -> instant 1.0)
    let mut rev_mid = KodoEngine::new_live();
    rev_mid.arm_cold_boot_reveal();
    rev_mid.begin_cold_boot_reveal();
    let tm = step_frames(&mut rev_mid, 5, 1.0 / 60.0, 0.0);
    assert!(rev_mid.frame().wake > 0.05 && rev_mid.frame().wake < 0.85);
    rev_mid.handle_input(KodoInput::ReverseChanged { engaged: true }, tm);
    assert_eq!(rev_mid.frame().wake, 1.0);
    assert_eq!(rev_mid.frame().reverse.w, 1.0);
}

#[test]
fn issue_43_first_idr_carplay_attach_mid_reveal_non_hijack_and_cross_interrupts() {
    // 1. Pre-IDR Stage 1 (paired phone, carplay_live=false): Connecting status, cp_bg_vis==0.0, stays Home
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, true)]);
    eng.arm_cold_boot_reveal();
    eng.begin_cold_boot_reveal();
    let mut t = step_frames(&mut eng, 5, 1.0 / 60.0, 0.0);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().carplay.status, CarPlayLinkStatus::Connecting);
    assert!(!eng.frame().carplay.live);
    assert_eq!(eng.frame().carplay.bg_vis, 0.0);

    // 2. Mid-reveal First IDR bound -> overlaps wake->1.0 & unified cp_w/cp_unblur->1.0 cleanly into Screen::CarPlay!
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(eng.frame().carplay.live);
    let mut max_cp = 0.0f32;
    let mut cp_at_267ms = 0.0f32;
    for i in 1..=35 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        max_cp = max_cp.max(eng.frame().carplay.w);
        if i == 16 {
            cp_at_267ms = eng.frame().carplay.w;
        }
    }
    assert!(
        cp_at_267ms >= 0.90,
        "CarPlay rack-focus should be >=90% by ~267ms: got {cp_at_267ms}"
    );
    assert!(
        max_cp <= 1.001,
        "CarPlay rack-focus must be critically damped: max={max_cp}"
    );
    assert!(eng.frame().wake >= 0.99);
    assert!(eng.frame().carplay.w >= 0.99);

    // 3. Cross-interrupt matrix: SSP Confirm + Reverse 0ms + Sleep inhibit + CarPlay disconnect
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    eng.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("Guest iPhone"),
            passkey: 482_913,
        },
        t + 0.02,
    );
    t = step_frames(&mut eng, 10, 1.0 / 60.0, t + 0.02);
    assert!(eng.frame().confirm.active.is_some());
    // HardKey::Right moves focus inside Confirm Overlay (does NOT rotate underlying Home!)
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t);
    assert!(eng.frame().confirm.focus_right);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);

    // Reverse preempts Confirm Overlay at 0ms AND inhibits sleep!
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.01);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert_eq!(eng.frame().confirm.w, 0.0);
    assert!(eng.frame().confirm.active.is_none());
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t + 0.02);
    assert!(
        eng.frame().awake,
        "FMVSS 111 must inhibit sleep during Reverse"
    );
    // Cancel pending sleep, exit Reverse, then disconnect CarPlay while on CarPlay
    eng.handle_input(KodoInput::WakeSleep { awake: true }, t + 0.03);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.04);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t + 0.05);
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 0.06);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert!(!eng.frame().carplay.live);
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t + 0.06);
    assert!(
        eng.frame().carplay.bg_vis < 0.02,
        "cp_bg_vis must decay to 0 on CarPlay disconnect"
    );
    let _ = t;
}

#[test]
fn drive3_reverse_camera_warmup_suppresses_error_and_fades_in_150ms() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // (a) Shift into Reverse while ADV7182 is warming up (IN_LOCK == 0):
    //     instant 0 ms cut to Screen::Reverse on pure #000000 obsidian with error banner SUPPRESSED!
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        t,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(
        eng.frame().reverse.w,
        0.0,
        "Drive #8: keep outgoing view crisp during ADV7182 warmup while FMVSS 111 locks Screen::Reverse at 0 ms"
    );
    assert!(!eng.frame().reverse.camera.is_live());
    assert!(eng.frame().reverse.camera.is_warming_up());
    assert!(
        !eng.frame().reverse.camera.is_unavailable(),
        "must suppress 'Camera Signal Unavailable' during <= 1.5 s OEM camera warm-up"
    );
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);

    // Hold warm-up across ~350 ms OEM camera power-up with repeated 60 Hz polling inputs
    for _ in 0..21 {
        t += 1.0 / 60.0;
        eng.handle_input(
            KodoInput::ReverseCameraSignal {
                locked: false,
                warming_up: true,
            },
            t,
        );
        eng.step(1.0 / 60.0, t);
        assert!(eng.frame().reverse.camera.is_warming_up());
        assert!(!eng.frame().reverse.camera.is_unavailable());
        assert_eq!(eng.frame().reverse.video_alpha, 0.0);
    }

    // (b) ADV7182 locks (IN_LOCK == 1): smoothly ramp reverse_video_alpha 0.0 -> 1.0 over 200 ms
    //     using cubic ease-out 1 - (1 - t)^3 (zero harsh pop, unaffected by 60 Hz repeated ticks!).
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t,
    );
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert!(eng.frame().reverse.camera.is_live());
    assert!(!eng.frame().reverse.camera.is_warming_up());
    assert!(!eng.frame().reverse.camera.is_unavailable());
    assert_eq!(
        eng.frame().reverse.video_alpha,
        0.0,
        "first instant of lock starts fade cleanly at 0.0 (no harsh pop)"
    );

    let mut prev_alpha = 0.0f32;
    let mut mid_alpha = 0.0f32;
    for i in 1..=12 {
        t += 1.0 / 60.0;
        eng.handle_input(
            KodoInput::ReverseCameraSignal {
                locked: true,
                warming_up: false,
            },
            t,
        );
        eng.step(1.0 / 60.0, t);
        let a = eng.frame().reverse.video_alpha;
        assert!(
            a > prev_alpha,
            "fade-in alpha must be strictly increasing at step {i}: prev={prev_alpha}, cur={a}"
        );
        if i == 3 {
            // 50 ms / 200 ms -> t = 0.25 -> 1 - 0.75^3 = 0.578125
            mid_alpha = a;
        }
        prev_alpha = a;
    }
    assert!(
        (mid_alpha - (1.0 - 0.75_f32.powi(3))).abs() < 0.03,
        "50 ms cubic ease-out over 200 ms should be ~0.578, got {mid_alpha}"
    );
    assert!(
        (eng.frame().reverse.video_alpha - 1.0).abs() < 1e-4,
        "alpha must reach 1.0 by 200 ms (12 frames), got {}",
        eng.frame().reverse.video_alpha
    );
}

#[test]
fn drive3_reverse_camera_warmup_timeout_and_dead_capture_fail_safe() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // (c) Warm-up that never locks (> 1.5 s) MUST trip FMVSS 111 fail-safe even under 60 Hz polls!
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        t,
    );
    // At 1.45 s (87 frames): still within 1.5 s grace window
    for _ in 0..87 {
        t += 1.0 / 60.0;
        eng.handle_input(
            KodoInput::ReverseCameraSignal {
                locked: false,
                warming_up: true,
            },
            t,
        );
        eng.step(1.0 / 60.0, t);
    }
    assert!(eng.frame().reverse.camera.is_warming_up());
    assert!(!eng.frame().reverse.camera.is_unavailable());

    // Cross 1.50 s -> fail-safe triggers "Camera Signal Unavailable"!
    for _ in 0..5 {
        t += 1.0 / 60.0;
        eng.handle_input(
            KodoInput::ReverseCameraSignal {
                locked: false,
                warming_up: true,
            },
            t,
        );
        eng.step(1.0 / 60.0, t);
    }
    assert!(!eng.frame().reverse.camera.is_warming_up());
    assert!(
        eng.frame().reverse.camera.is_unavailable(),
        "unlocked warm-up > 1.5 s must fall back to 'Camera Signal Unavailable'"
    );
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);

    // Dead / absent capture process (warming_up=false, locked=false) triggers error immediately at t=0!
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.02);
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: false,
        },
        t + 0.04,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.06);
    assert!(!eng.frame().reverse.camera.is_warming_up());
    assert!(
        eng.frame().reverse.camera.is_unavailable(),
        "dead/absent capture process must immediately show 'Camera Signal Unavailable'"
    );
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);

    // Mid-Reverse signal drop (locked -> dead) immediately blacks out & shows unavailable!
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t + 0.08,
    );
    t = step_frames(&mut eng, 12, 1.0 / 60.0, t + 0.08);
    assert!((eng.frame().reverse.video_alpha - 1.0).abs() < 1e-4);
    eng.handle_input(KodoInput::CameraSignalChanged(false), t + 0.02);
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);
    assert!(eng.frame().reverse.camera.is_unavailable());
}

#[test]
fn drive3_reverse_camera_legacy_bench_fade_and_exit_reset() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // (d) Legacy bench mode: CameraSignalChanged(true) before Reverse still gets crisp 150 ms fade-in!
    eng.handle_input(KodoInput::CameraSignalChanged(true), t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert!(eng.frame().reverse.camera.is_live());
    assert!(!eng.frame().reverse.camera.is_unavailable());
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);

    // Step 4 frames (66.7 ms): mid-fade; duplicate ReverseChanged { engaged: true } MUST NOT reset fade!
    t = step_frames(&mut eng, 4, 1.0 / 60.0, t);
    let mid = eng.frame().reverse.video_alpha;
    assert!(
        mid > 0.5 && mid < 0.95,
        "expected mid-fade alpha, got {mid}"
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert!(
        (eng.frame().reverse.video_alpha - mid).abs() < 1e-5,
        "duplicate ReverseChanged(true) must not reset active fade"
    );

    // Finish 200 ms fade to 1.0 (12 frames total at 60 Hz)
    t = step_frames(&mut eng, 9, 1.0 / 60.0, t);
    assert!((eng.frame().reverse.video_alpha - 1.0).abs() < 1e-4);

    // (e) Exit Reverse resets fade cleanly -> next Reverse shift fades in freshly from 0.0!
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.02);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);

    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.04);
    assert_eq!(
        eng.frame().reverse.video_alpha,
        0.0,
        "second Reverse entry must reset fade cleanly back to 0.0"
    );
    t = step_frames(&mut eng, 13, 1.0 / 60.0, t + 0.04);
    assert!((eng.frame().reverse.video_alpha - 1.0).abs() < 1e-4);
    let _ = t;
}

fn assert_home_carplay_choreography_and_acc_off_exhale(
    eng: &mut KodoEngine,
    home_tz_awake: f32,
    mut t: f64,
) {
    // 5. Unified Home -> CarPlay choreography
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    t = step_frames(eng, 20, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(eng, 6, 1.0 / 60.0, t);
    assert_eq!(eng.frame().carplay.enter_from, Some(Screen::Home));
    assert!(
        (eng.frame().carplay.enter_plane_alpha - 1.0).abs() < 1e-4,
        "<= 350 ms cold IDR grace must keep outgoing Home plane calm at alpha=1.0, got {}",
        eng.frame().carplay.enter_plane_alpha
    );
    assert_eq!(
        eng.frame().carplay.unblur,
        0.0,
        "Home->CarPlay must hold blurred until fresh CarPlay DMABUF binds"
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    t = step_frames(eng, 3, 1.0 / 60.0, t);
    assert!(
        eng.frame().carplay.unblur > 0.3 && eng.frame().carplay.unblur < 0.55,
        "50 ms unified entry should be mid-dissolve, got {}",
        eng.frame().carplay.unblur
    );
    assert!(
        eng.frame().carplay.enter_plane_alpha > 0.0 && eng.frame().carplay.enter_plane_alpha < 1.0,
        "outgoing Home plane should dissolve smoothly over p in 0..0.55, got {}",
        eng.frame().carplay.enter_plane_alpha
    );
    assert!(
        eng.frame().pose_home.pos[2] < -20.0 && eng.frame().pose_home.rot[0] > 0.03,
        "outgoing Home plane must recede -130 px and hinge +0.14 rad in lockstep with unblur"
    );
    t = step_frames(eng, 4, 1.0 / 60.0, t);
    assert!(
        eng.frame().carplay.unblur > 0.55 && eng.frame().carplay.unblur < 1.0,
        "117 ms unified entry should be past dissolve end, got {}",
        eng.frame().carplay.unblur
    );
    assert_eq!(
        eng.frame().carplay.enter_plane_alpha,
        0.0,
        "outgoing plane alpha must reach 0.0 once p >= 0.55"
    );
    t = step_frames(eng, 14, 1.0 / 60.0, t);
    assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);
    assert_eq!(eng.frame().carplay.enter_from, None);

    // 6. Quick R -> D during warmup (never locked!) snaps cleanly back with ZERO blur exit
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    t = step_frames(eng, 15, 1.0 / 60.0, t);
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        t,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    t = step_frames(eng, 5, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert_eq!(eng.frame().reverse.w, 0.0);

    // 7. Issue #58 ACC-OFF Horizon Exhale + cancel + Reverse preempt + RequestDeepSleep
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t);
    t = step_frames(eng, 6, 1.0 / 60.0, t);
    assert!(
        eng.frame().wake > 0.30 && eng.frame().wake < 0.70,
        "100 ms ACC-OFF exhale should be mid-collapse, got {}",
        eng.frame().wake
    );
    assert!(
        eng.frame().pose_home.pos[2] < home_tz_awake - 10.0,
        "ACC-OFF exhale must apply subtle -3% Z-recede (awake tz={home_tz_awake}, exhale tz={})",
        eng.frame().pose_home.pos[2]
    );

    eng.handle_input(KodoInput::WakeSleep { awake: true }, t);
    assert!(eng.frame().awake);
    t = step_frames(eng, 30, 1.0 / 60.0, t);
    assert!(eng.frame().wake > 0.98);

    eng.handle_input(KodoInput::WakeSleep { awake: false }, t);
    t = step_frames(eng, 4, 1.0 / 60.0, t);
    assert!(eng.frame().wake < 0.90);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert!(eng.frame().awake);
    assert_eq!(
        eng.frame().wake,
        1.0,
        "Reverse must snap wake=1.0 at 0 ms mid-exhale"
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    t = step_frames(eng, 20, 1.0 / 60.0, t);

    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t);
    t = step_frames(eng, 14, 1.0 / 60.0, t);
    assert!(
        eng.frame().wake < 0.015,
        "220 ms exhale must reach black, got {}",
        eng.frame().wake
    );
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::RequestDeepSleep),
        "RequestDeepSleep must fire within <= 250 ms quiesce window"
    );

    // 8. Authoritative amp level 0..3 & open Volume HUD stream preservation
    eng.handle_input(KodoInput::WakeSleep { awake: true }, t);
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 2,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        t,
    );
    eng.step(1.0 / 60.0, t + 1.0 / 60.0);
    assert_eq!(eng.frame().volume.stream, AudioStream::Music);
    assert_eq!(eng.frame().volume.level, 2);
    eng.handle_input(
        KodoInput::ActiveAudioStreamChanged(AudioStream::Phone),
        t + 0.05,
    );
    assert_eq!(
        eng.frame().volume.stream,
        AudioStream::Music,
        "an open Music Volume HUD must NEVER mutate into Phone mid-display"
    );
}

#[test]
fn drive8_single_pass_reverse_transitions_home_carplay_choreography_and_acc_off_exhale() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 30, 1.0 / 60.0, 0.0);
    let home_tz_awake = eng.frame().pose_home.pos[2];

    // 1. Reverse entry during <= 1.5 s ADV7182 warmup
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        t,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    t = step_frames(&mut eng, 6, 1.0 / 60.0, t);
    assert!(eng.frame().reverse.camera.is_warming_up());
    assert!(!eng.frame().reverse.camera.is_unavailable());
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);

    // 2. Lock CVBS -> smooth 200 ms easeOutCubic optical crossfade (0.0 -> 1.0)!
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t,
    );
    t = step_frames(&mut eng, 6, 1.0 / 60.0, t);
    assert!(
        eng.frame().reverse.video_alpha > 0.5 && eng.frame().reverse.video_alpha < 0.99,
        "100 ms easeOutCubic Reverse entry should be mid-crossfade, got {}",
        eng.frame().reverse.video_alpha
    );
    t = step_frames(&mut eng, 8, 1.0 / 60.0, t);
    assert!((eng.frame().reverse.video_alpha - 1.0).abs() < 1e-4);

    // 3. Reverse -> Native Home exit: single seamless 240 ms easeOutCubic DissolvingToNative -> Idle!
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::DissolvingToNative
    );
    t = step_frames(&mut eng, 6, 1.0 / 60.0, t);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::DissolvingToNative
    );
    assert!(
        eng.frame().reverse.exit_progress > 0.4 && eng.frame().reverse.exit_progress < 0.99,
        "100 ms Reverse exit dissolve should be mid-ramp, got {}",
        eng.frame().reverse.exit_progress
    );
    t = step_frames(&mut eng, 10, 1.0 / 60.0, t);
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert_eq!(eng.frame().reverse.w, 0.0);

    // 4. Reverse -> CarPlay exit when video paused during Reverse: HoldingCarPlay -> 240 ms UnblurringCarPlay -> Idle!
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);

    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    t = step_frames(&mut eng, 15, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::HoldingCarPlay
    );
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::HoldingCarPlay
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    assert_eq!(eng.frame().reverse.w, 0.0);
    t = step_frames(&mut eng, 4, 1.0 / 60.0, t);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    t = step_frames(&mut eng, 16, 1.0 / 60.0, t);
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);

    assert_home_carplay_choreography_and_acc_off_exhale(&mut eng, home_tz_awake, t);
}

#[test]
fn cold_boot_reveal_anchors_first_post_frame1_steps_to_one_vsync() {
    // Reference engine stepping strictly at 1/60s from Frame 1 onward
    let mut ref_eng = KodoEngine::new_live();
    ref_eng.arm_cold_boot_reveal();
    ref_eng.begin_cold_boot_reveal();

    // Real-silicon engine experiencing a 50 ms Frame-1 shader-compile stall before Frame 2
    let mut hw_eng = KodoEngine::new_live();
    hw_eng.arm_cold_boot_reveal();
    hw_eng.begin_cold_boot_reveal();

    let vsync = 1.0 / 60.0;
    ref_eng.step(vsync, vsync as f64);
    hw_eng.step(vsync, vsync as f64);
    assert!((hw_eng.frame().wake - ref_eng.frame().wake).abs() < 1e-6);

    // Frame 2 arrives 50 ms later (0.05 s): MUST clamp to <= 1/60 s so the reveal sweeps smoothly
    // without a 2.1x jump!
    ref_eng.step(vsync, (2.0 * vsync) as f64);
    hw_eng.step(0.050, (vsync + 0.050) as f64);
    assert!(
        (hw_eng.frame().wake - ref_eng.frame().wake).abs() < 1e-6,
        "post-Frame-1 stall dt=0.05s must anchor identically to 16.67ms (hw={}, ref={})",
        hw_eng.frame().wake,
        ref_eng.frame().wake
    );

    // Frame 3 arriving 35 ms later while reveal is still active (wake < 0.995) MUST ALSO clamp
    // to <= 1/60 s so early boot jitter never teleports mid-reveal!
    ref_eng.step(vsync, (3.0 * vsync) as f64);
    hw_eng.step(0.035, (vsync + 0.085) as f64);
    assert!(
        (hw_eng.frame().wake - ref_eng.frame().wake).abs() < 1e-6,
        "all reveal frames while wake < 0.995 must stay anchored to <= 16.67ms (hw={}, ref={})",
        hw_eng.frame().wake,
        ref_eng.frame().wake
    );

    // Once wake settles >= 0.995, the reveal clamp clears cleanly and normal dt resumes!
    let mut t = 0.2;
    for _ in 0..35 {
        t += vsync as f64;
        ref_eng.step(vsync, t);
        hw_eng.step(vsync, t);
    }
    assert!(hw_eng.frame().wake >= 0.995);
    ref_eng.handle_input(KodoInput::CommanderRotate(1), t);
    hw_eng.handle_input(KodoInput::CommanderRotate(1), t);
    ref_eng.step(vsync, t + vsync as f64);
    hw_eng.step(0.035, t + 0.035);
    assert!(
        hw_eng.frame().home_scroll > ref_eng.frame().home_scroll,
        "after wake settles >= 0.995, normal dt clamping resumes cleanly"
    );
}

#[test]
fn v1_silicon_p0_cold_reverse_boot_snaps_alpha_1_and_restores_mid_drive_fade() {
    // 1. Cold boot / watchdog respawn into Reverse while ADV7182 is still warming up:
    let mut eng = KodoEngine::new_live();
    eng.enter_cold_reverse_boot(false, true);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert!(eng.frame().reverse.cold_boot);
    assert!(eng.frame().reverse.camera.is_warming_up());
    assert!(!eng.frame().reverse.camera.is_unavailable());
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert_eq!(eng.frame().reverse.video_alpha, 0.0);

    // ADV7182 locks -> direct 0 ms FMVSS 111 cut (alpha == 1.0 immediately, zero mist/Kawase fade!)
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        0.02,
    );
    assert_eq!(eng.frame().reverse.video_alpha, 1.0);
    assert!(eng.frame().reverse.cold_boot);

    // 2. Cold respawn mid-Reverse when camera is ALREADY locked (`camera_sig_state == 2`):
    let mut eng_locked = KodoEngine::new_live();
    eng_locked.enter_cold_reverse_boot(true, false);
    assert_eq!(eng_locked.frame().screen, Screen::Reverse);
    assert!(eng_locked.frame().reverse.cold_boot);
    assert!(eng_locked.frame().reverse.camera.is_live());
    assert_eq!(eng_locked.frame().reverse.video_alpha, 1.0);
    assert_eq!(eng_locked.frame().reverse.w, 1.0);

    // 3. Shifting out of Reverse clears `cold_reverse_boot`; next mid-drive Reverse shift
    //    restores the normal 200 ms optical crossfade starting at alpha == 0.0!
    eng_locked.handle_input(KodoInput::ReverseChanged { engaged: false }, 0.5);
    assert_eq!(eng_locked.frame().screen, Screen::Home);
    assert!(!eng_locked.frame().reverse.cold_boot);

    let t = step_frames(&mut eng_locked, 30, 1.0 / 60.0, 0.5);
    eng_locked.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(eng_locked.frame().screen, Screen::Reverse);
    assert!(!eng_locked.frame().reverse.cold_boot);
    assert_eq!(
        eng_locked.frame().reverse.video_alpha,
        0.0,
        "subsequent mid-drive Reverse entry must keep smooth 200 ms fade-in"
    );
}

#[test]
fn wave20c_single_phase_reverse_exit_and_zero_transient_restarting_flash() {
    let mut eng = wake_engine();
    let mut t = 2.0;

    // 1. Pillar 2: Live CarPlay -> Reverse -> CarPlay enters UnblurringCarPlay on Frame 0 (single
    //    240 ms easeOutCubic cross-dissolve, zero 2-phase Blurring step!).
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(&mut eng, 24, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    t = step_frames(&mut eng, 16, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::Reverse);

    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    assert_eq!(eng.frame().reverse.w, 0.0);
    // Mid-sweep progress is monotonic easeOutCubic over 240 ms and settles cleanly to Idle.
    let mut prev_p = 0.0f32;
    for _ in 0..14 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        if eng.frame().reverse.exit_phase == ReverseExitPhase::UnblurringCarPlay {
            assert!(eng.frame().reverse.exit_progress > prev_p);
            prev_p = eng.frame().reverse.exit_progress;
        }
    }
    t = step_frames(&mut eng, 2, 1.0 / 60.0, t);
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);

    // 2. Pillar 2 edge case: CarPlay disconnects while in Reverse -> exits cleanly into Home
    //    via single-phase DissolvingToNative (never stuck in HoldingCarPlay!).
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    t = step_frames(&mut eng, 16, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::CarPlayConnected(false), t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::DissolvingToNative
    );
    t = step_frames(&mut eng, 1, 1.0 / 60.0, t);
    assert!((eng.frame().screen_w[0] - 1.0).abs() < 1e-4);
    t = step_frames(&mut eng, 15, 1.0 / 60.0, t);
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);

    // 3. Pillar 3: Boot Options & RebootToStock emit their KodoAction cleanly with ZERO transient
    //    "Opening Boot Options…" / "Restarting to Mazda Connect…" flash, while interlocks STILL show!
    eng.set_system_lifecycle(SystemLifecycleUiState::default()); // parked, no interlocks
    let _ = eng.drain_actions().count();
    eng.activate_settings_action(SettingsRowAction::BootOptions);
    assert!(
        eng.frame().status_notice.is_empty(),
        "BootOptions must not flash transient Opening notice: {:?}",
        eng.frame().status_notice.as_str()
    );
    assert!(matches!(
        eng.frame().lifecycle_op_visible,
        LifecycleOpState::Idle
    ));
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestEnterBootMenu]
    );

    eng.activate_settings_action(SettingsRowAction::RebootToStock);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::RebootToStock));
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.02);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    assert!(eng.frame().confirm.active.is_none());
    assert!(
        eng.frame().status_notice.is_empty(),
        "RebootToStock confirm must not flash transient Restarting notice: {:?}",
        eng.frame().status_notice.as_str()
    );
    assert!(matches!(
        eng.frame().lifecycle_op_visible,
        LifecycleOpState::Idle
    ));
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestRebootToStock]
    );

    // Safety interlock block MUST still display clear 3 s feedback (does NOT reboot!).
    eng.set_vehicle_speed_kph_x10(120);
    eng.activate_settings_action(SettingsRowAction::BootOptions);
    assert!(
        !eng.frame().status_notice.is_empty(),
        "interlock block must still display park-required notice"
    );
    assert!(eng.drain_actions().next().is_none());
}

fn live_engine_with_cached_phone() -> KodoEngine {
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, false)]);
    eng
}

fn assert_boot_veil_inputs_and_timeout(dt: f32) {
    // 5. HardKey::Music & HardKey::Nav disarm auto-launch, dissolve Veil, AND jump straight to target!
    for (key, exp_screen) in [(HardKey::Music, Screen::Fm), (HardKey::Nav, Screen::Maps)] {
        let mut eng = live_engine_with_cached_phone();
        assert!(eng.try_arm_boot_veil());
        eng.handle_input(KodoInput::KeyPress(key), 1.0);
        assert_eq!(eng.frame().screen, exp_screen);
        assert_eq!(eng.boot_veil_phase(), BootVeilPhase::ExitingToHome);
        assert!(!eng.frame().boot_auto_launch_armed);
    }

    // 6. Phone-absent 8.0 s fallback cleanly dissolves Veil to Home (never stuck on black!).
    let mut eng_to = live_engine_with_cached_phone();
    assert!(eng_to.try_arm_boot_veil());
    let mut t_to = step_frames(&mut eng_to, 470, dt, 0.0);
    assert_eq!(eng_to.boot_veil_phase(), BootVeilPhase::Active);
    t_to = step_frames(&mut eng_to, 15, dt, t_to);
    assert_eq!(eng_to.boot_veil_phase(), BootVeilPhase::ExitingToHome);
    let _ = step_frames(&mut eng_to, 12, dt, t_to);
    assert_eq!(eng_to.boot_veil_phase(), BootVeilPhase::Inactive);
    assert_eq!(eng_to.frame().screen, Screen::Home);

    // 7. BlueZ `bt_ready=true && devices=[]` immediately exits Veil to Home.
    let mut eng_bt = live_engine_with_cached_phone();
    assert!(eng_bt.try_arm_boot_veil());
    eng_bt.set_paired_devices(&[]);
    assert_eq!(eng_bt.boot_veil_phase(), BootVeilPhase::ExitingToHome);

    // 8. Blocking modal (USB OS bundle prompt / SSP passkey) immediately clears Veil.
    let mut eng_usb = live_engine_with_cached_phone();
    assert!(eng_usb.try_arm_boot_veil());
    eng_usb.handle_input(
        KodoInput::UsbOsBundleChanged(Some(UsbOsBundleUi::new(
            "Greenlight",
            "2.2.0",
            "fp-w22b",
            true,
        ))),
        1.0,
    );
    assert_eq!(eng_usb.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(matches!(
        eng_usb.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { .. })
    ));
}

fn assert_boot_veil_carplay_reverse_and_prewake(dt: f32) {
    // 9. CarPlay connects before first IDR: Veil holds smooth, then first live IDR triggers ExitingToCarPlay!
    let mut eng_cp = live_engine_with_cached_phone();
    assert!(eng_cp.try_arm_boot_veil());
    let mut t_cp = step_frames(&mut eng_cp, 120, dt, 0.0);
    eng_cp.handle_input(KodoInput::CarPlayConnected(true), t_cp);
    assert!(eng_cp.is_pending_carplay_foreground());
    assert_eq!(
        eng_cp.boot_veil_phase(),
        BootVeilPhase::Active,
        "Veil must hold cleanly while waiting on first CarPlay IDR"
    );
    eng_cp.handle_input(KodoInput::CarPlayVideoReady(true), t_cp + 0.2);
    assert_eq!(eng_cp.frame().screen, Screen::CarPlay);
    assert_eq!(eng_cp.boot_veil_phase(), BootVeilPhase::ExitingToCarPlay);
    assert!(eng_cp.frame().carplay.enter_from_boot_veil);
    assert_eq!(
        eng_cp.frame().carplay.enter_plane_alpha,
        0.0,
        "Home plane must never flash during Veil -> CarPlay!"
    );
    t_cp = step_frames(&mut eng_cp, 5, dt, t_cp + 0.2);
    assert_eq!(eng_cp.boot_veil_phase(), BootVeilPhase::ExitingToCarPlay);
    assert_eq!(eng_cp.frame().carplay.unblur, 0.0);
    t_cp = step_frames(&mut eng_cp, 5, dt, t_cp);
    assert_eq!(eng_cp.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(eng_cp.frame().carplay.enter_from_boot_veil);
    let _ = step_frames(&mut eng_cp, 22, dt, t_cp);
    assert!(!eng_cp.frame().carplay.enter_from_boot_veil);
    assert!(eng_cp.frame().carplay.unblur >= 0.999);

    // 10. Reverse gear preemption & return
    let mut eng_rev = live_engine_with_cached_phone();
    assert!(eng_rev.try_arm_boot_veil());
    let mut t_rev = step_frames(&mut eng_rev, 60, dt, 0.0);
    eng_rev.handle_input(KodoInput::ReverseChanged { engaged: true }, t_rev);
    assert_eq!(eng_rev.frame().screen, Screen::Reverse);
    t_rev = step_frames(&mut eng_rev, 120, dt, t_rev);
    assert!((eng_rev.frame().boot_veil.elapsed_s - 1.0).abs() < 0.05);
    eng_rev.handle_input(KodoInput::ReverseChanged { engaged: false }, t_rev);
    assert_eq!(eng_rev.frame().screen, Screen::Home);
    assert_eq!(eng_rev.boot_veil_phase(), BootVeilPhase::Active);

    eng_rev.handle_input(KodoInput::ReverseChanged { engaged: true }, t_rev + 0.1);
    eng_rev.handle_input(KodoInput::CarPlayConnected(true), t_rev + 0.2);
    eng_rev.handle_input(KodoInput::CarPlayVideoReady(true), t_rev + 0.3);
    eng_rev.handle_input(KodoInput::ReverseChanged { engaged: false }, t_rev + 0.4);
    assert_eq!(eng_rev.frame().screen, Screen::CarPlay);
    assert_eq!(eng_rev.boot_veil_phase(), BootVeilPhase::Inactive);

    // 11. Door-Open Stealth Pre-Wake
    let mut eng_pw = live_engine_with_cached_phone();
    eng_pw.enter_cold_stealth_sleep();
    eng_pw.arm_boot_veil_for_wake();
    assert!(!eng_pw.frame().awake);
    assert_eq!(eng_pw.boot_veil_phase(), BootVeilPhase::Inactive);
    eng_pw.handle_input(KodoInput::WakeSleep { awake: true }, 2.0);
    assert!(eng_pw.frame().awake);
    assert_eq!(eng_pw.boot_veil_phase(), BootVeilPhase::Active);
    assert_eq!(eng_pw.frame().boot_veil.elapsed_s, 0.0);
}

#[test]
fn wave22b_boot_veil_lifecycle_carplay_user_inputs_timeout_modals_and_reverse() {
    let dt = 1.0 / 60.0;

    // 1. Cold boot with 0 paired phones MUST skip Boot Veil cleanly to Home.
    let mut empty = KodoEngine::new_live();
    assert!(!empty.try_arm_boot_veil());
    assert_eq!(empty.boot_veil_phase(), BootVeilPhase::Inactive);
    assert_eq!(empty.boot_veil_device_label(), "Connecting…");

    // 2. Cold boot with cached paired phone arms Boot Veil with exact device label.
    let mut eng = live_engine_with_cached_phone();
    assert!(eng.try_arm_boot_veil());
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Active);
    assert!(eng.frame().boot_veil_visible());
    assert_eq!(eng.boot_veil_device_label(), "Alexander’s iPhone");
    assert_eq!(eng.frame().boot_veil.alpha, 1.0);
    assert_eq!(eng.frame().boot_veil.scale, 1.0);

    // 3. Volume knob + right-edge Volume crescent touch drag over Boot Veil MUST NOT disarm
    let mut t = 0.0f64;
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 28,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        t,
    );
    t = step_frames(&mut eng, 20, dt, t);
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Active);
    assert!(eng.frame().boot_auto_launch_armed);
    assert_ne!(eng.frame().volume.phase, VolHudPhase::Hidden);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 720.0,
            y: 240.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 720.0,
            y: 220.0,
        },
        t + 0.05,
    );
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Active);
    assert!(eng.frame().boot_auto_launch_armed);
    let _ = eng.drain_actions().count();

    // 4. Touching glass outside Volume crescent disarms boot_auto_launch_armed & dissolves Veil
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 240.0,
        },
        t + 0.1,
    );
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::ExitingToHome);
    assert!(!eng.frame().boot_auto_launch_armed);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 240.0,
        },
        t + 0.15,
    );
    assert!(
        eng.drain_actions().next().is_none(),
        "dismiss tap on Boot Veil must not blindly trigger a Home Stop 0 action"
    );
    t = step_frames(&mut eng, 4, dt, t + 0.2);
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::ExitingToHome);
    assert!(eng.frame().boot_veil.alpha > 0.05 && eng.frame().boot_veil.alpha < 0.95);
    assert!(eng.frame().boot_veil.scale < 1.0 && eng.frame().boot_veil.scale >= 0.96);
    let _ = step_frames(&mut eng, 10, dt, t);
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(!eng.frame().boot_veil_visible());

    assert_boot_veil_inputs_and_timeout(dt);
    assert_boot_veil_carplay_reverse_and_prewake(dt);
}

fn prewake_engine() -> KodoEngine {
    let mut eng = live_engine_with_cached_phone();
    eng.enter_cold_stealth_sleep();
    eng.arm_boot_veil_for_wake();
    eng
}

fn assert_prewake_no_idr_reverse_and_modal(dt: f32) {
    // 2. Pre-wake + CarPlay live WITHOUT first IDR yet -> dark Screen::CarPlay, lifts over 320 ms on IDR
    let mut eng_no_idr = prewake_engine();
    eng_no_idr.handle_input(KodoInput::CarPlayConnected(true), 5.95);
    assert!(!eng_no_idr.frame().carplay.video_ready);

    eng_no_idr.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    assert!(eng_no_idr.frame().awake);
    assert_eq!(eng_no_idr.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(!eng_no_idr.is_pending_carplay_foreground());
    assert_eq!(eng_no_idr.frame().screen, Screen::CarPlay);
    assert!(eng_no_idr.frame().carplay.enter_from_boot_veil);
    assert_eq!(eng_no_idr.frame().carplay.unblur, 0.0);
    assert!(!eng_no_idr.frame().boot_auto_launch_armed);

    eng_no_idr.handle_input(KodoInput::CarPlayVideoReady(true), 6.1);
    assert_eq!(eng_no_idr.frame().screen, Screen::CarPlay);
    assert_eq!(eng_no_idr.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(eng_no_idr.frame().carplay.enter_from_boot_veil);
    let _ = step_frames(&mut eng_no_idr, 24, dt, 6.1);
    assert!(eng_no_idr.frame().carplay.unblur >= 0.999);
    assert!(!eng_no_idr.frame().carplay.enter_from_boot_veil);

    // 3. Pre-wake + CarPlay live + Reverse engaged -> FMVSS 111 Reverse wins (0 ms)!
    let mut eng_rev = prewake_engine();
    eng_rev.handle_input(KodoInput::CarPlayConnected(true), 5.0);
    eng_rev.handle_input(KodoInput::CarPlayVideoReady(true), 5.1);
    eng_rev.handle_input(KodoInput::ReverseChanged { engaged: true }, 5.5);
    eng_rev.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    assert_eq!(eng_rev.frame().screen, Screen::Reverse);
    assert_eq!(eng_rev.boot_veil_phase(), BootVeilPhase::Inactive);

    // 4. Pre-wake + CarPlay live + USB OS Bundle modal -> blocking modal wins over direct CarPlay!
    let mut eng_modal = prewake_engine();
    eng_modal.handle_input(KodoInput::CarPlayConnected(true), 5.0);
    eng_modal.handle_input(KodoInput::CarPlayVideoReady(true), 5.1);
    eng_modal.handle_input(
        KodoInput::UsbOsBundleChanged(Some(UsbOsBundleUi {
            label: StackStr::from_str_trunc("Greenlight 2.3.0"),
            name: StackStr::from_str_trunc("Greenlight"),
            version: StackStr::from_str_trunc("2.3.0"),
            fingerprint: StackStr::from_str_trunc("fp-w23b"),
            can_install: true,
        })),
        5.2,
    );
    eng_modal.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    assert!(eng_modal.frame().awake);
    assert_eq!(eng_modal.frame().screen, Screen::Home);
    assert_eq!(eng_modal.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(matches!(
        eng_modal.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { .. })
    ));
}

#[test]
fn wave23b_stealth_prewake_acc_on_direct_carplay_pending_idr_veil_modal_and_reverse() {
    let dt = 1.0 / 60.0;

    // 1. Pre-wake + CarPlay live + DMABUF IDR ready -> ACC ON wakes straight into Screen::CarPlay
    let mut eng = prewake_engine();
    assert!(!eng.frame().awake);
    assert!(eng.frame().boot_auto_launch_armed);

    eng.handle_input(KodoInput::CarPlayConnected(true), 5.8);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 6.0);
    assert!(!eng.frame().awake);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(eng.frame().boot_auto_launch_armed);
    assert!(eng.frame().carplay.live);
    assert!(eng.frame().carplay.video_ready);

    eng.handle_input(KodoInput::WakeSleep { awake: true }, 24.5);
    assert!(eng.frame().awake);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(!eng.frame().boot_auto_launch_armed);
    assert!(!eng.is_pending_carplay_foreground());
    assert!(eng.frame().carplay.enter_from_boot_veil);
    assert_eq!(eng.frame().carplay.enter_start_bg_vis, 0.0);
    assert_eq!(eng.frame().carplay.enter_plane_alpha, 0.0);
    assert!((eng.frame().wake - 1.0).abs() < 1e-4);
    assert_eq!(eng.frame().screen_w[0], 0.0);

    let mut t = 24.5;
    for _ in 0..24 {
        t += dt as f64;
        eng.step(dt, t);
        assert_eq!(eng.frame().screen, Screen::CarPlay);
        assert_eq!(eng.frame().screen_w[0], 0.0);
        assert_eq!(eng.frame().carplay.enter_plane_alpha, 0.0);
    }
    assert!(eng.frame().carplay.unblur >= 0.999);
    assert!(eng.frame().carplay.w >= 0.999);
    assert_eq!(eng.cp_launch.return_target.screen, Screen::Home);
    assert_eq!(eng.cp_launch.return_target.home_idx, HOME_STOP_CARPLAY);

    assert_prewake_no_idr_reverse_and_modal(dt);
}

fn assert_oneshot_veil_and_stray_rotary() {
    // 3. Strict one-shot BootVeil invariant: NEVER replays after ACC crank dip (`true->false->true`)
    let mut eng_once = live_engine_with_cached_phone();
    assert!(eng_once.try_arm_boot_veil());
    assert!(!eng_once.try_arm_boot_veil(), "second arm must fail");
    eng_once.handle_input(KodoInput::WakeSleep { awake: false }, 1.0);
    eng_once.arm_boot_veil_for_wake();
    eng_once.handle_input(KodoInput::WakeSleep { awake: true }, 1.2);
    assert_eq!(eng_once.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(!eng_once.try_arm_boot_veil());

    // 4. Stray single-detent CommanderRotate(+-1) during active CarPlay handshake on BootVeil is ignored;
    //    deliberate spin (`delta >= 2`) dismisses immediately!
    let mut eng_rot = live_engine_with_cached_phone();
    assert!(eng_rot.try_arm_boot_veil());
    eng_rot.handle_input(KodoInput::CarPlayConnected(true), 1.0);
    assert!(eng_rot.is_pending_carplay_foreground());
    assert_eq!(eng_rot.boot_veil_phase(), BootVeilPhase::Active);
    eng_rot.handle_input(KodoInput::CommanderRotate(1), 1.05);
    eng_rot.handle_input(KodoInput::CommanderRotate(-1), 1.10);
    assert_eq!(
        eng_rot.boot_veil_phase(),
        BootVeilPhase::Active,
        "stray +-1 rotary detent during active CarPlay handshake must NOT dismiss Boot Veil"
    );
    assert!(eng_rot.is_pending_carplay_foreground());
    eng_rot.handle_input(KodoInput::CommanderRotate(2), 1.20);
    assert_eq!(eng_rot.boot_veil_phase(), BootVeilPhase::ExitingToHome);
    assert!(!eng_rot.is_pending_carplay_foreground());
}

#[test]
fn wave25_cold_reverse_exit_to_carplay_mid_reverse_lock_loss_oneshot_veil_and_stray_rotary() {
    let dt = 1.0 / 60.0;

    // 1. Cold-boot Reverse: holds pure obsidian for 0..1.5 s, then unavailable if never locked.
    let mut eng_cold = live_engine_with_cached_phone();
    eng_cold.enter_cold_reverse_boot(false, true);
    assert_eq!(eng_cold.frame().screen, Screen::Reverse);
    assert!(eng_cold.is_in_reverse());
    assert!(eng_cold.frame().reverse.cold_boot);
    assert!(eng_cold.frame().reverse.camera.hold_black_during_warmup());
    assert!(!eng_cold.frame().reverse.camera.is_unavailable());

    let mut t = step_frames(&mut eng_cold, 60, dt, 0.0);
    assert!(!eng_cold.frame().reverse.camera.is_unavailable());
    assert!(eng_cold.frame().reverse.camera.is_warming_up());
    t = step_frames(&mut eng_cold, 40, dt, t);
    assert!(eng_cold.frame().reverse.camera.is_unavailable());

    eng_cold.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t,
    );
    t = step_frames(&mut eng_cold, 2, dt, t);
    assert!(eng_cold.frame().reverse.camera.is_live());
    assert!(!eng_cold.frame().reverse.camera.is_unavailable());
    assert_eq!(eng_cold.frame().reverse.video_alpha, 1.0);

    // CarPlay connects during cold Reverse -> exiting Reverse jumps straight to Screen::CarPlay!
    eng_cold.handle_input(KodoInput::CarPlayConnected(true), t);
    eng_cold.handle_input(KodoInput::CarPlayVideoReady(true), t + 0.05);
    assert_eq!(eng_cold.frame().screen, Screen::Reverse);
    eng_cold.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.1);
    assert_eq!(eng_cold.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng_cold.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    assert!(!eng_cold.frame().reverse.cold_boot);
    assert_eq!(eng_cold.frame().screen_w[0], 0.0);
    t = step_frames(&mut eng_cold, 20, dt, t + 0.1);
    assert_eq!(eng_cold.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!(eng_cold.frame().carplay.unblur >= 0.999);

    // 2. Mid-Reverse camera lock loss holds black for 1.5 s then shows unavailable, plus rapid R<->D cycles
    eng_cold.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    eng_cold.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t + 0.05,
    );
    t = step_frames(&mut eng_cold, 15, dt, t + 0.05);
    assert_eq!(eng_cold.frame().screen, Screen::Reverse);
    assert!(eng_cold.frame().reverse.camera.is_live());

    eng_cold.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        t,
    );
    t = step_frames(&mut eng_cold, 30, dt, t);
    assert!(eng_cold.frame().reverse.camera.hold_black_during_warmup());
    assert_eq!(eng_cold.frame().reverse.w, 1.0);
    assert!(!eng_cold.frame().reverse.camera.is_unavailable());
    t = step_frames(&mut eng_cold, 70, dt, t);
    assert!(eng_cold.frame().reverse.camera.is_unavailable());

    for _ in 0..4 {
        eng_cold.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
        t = step_frames(&mut eng_cold, 4, dt, t);
        assert_eq!(eng_cold.frame().screen, Screen::CarPlay);
        eng_cold.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
        eng_cold.handle_input(
            KodoInput::ReverseCameraSignal {
                locked: true,
                warming_up: false,
            },
            t,
        );
        t = step_frames(&mut eng_cold, 4, dt, t);
        assert_eq!(eng_cold.frame().screen, Screen::Reverse);
    }
    eng_cold.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    let _ = step_frames(&mut eng_cold, 20, dt, t);
    assert_eq!(eng_cold.frame().screen, Screen::CarPlay);
    assert_eq!(eng_cold.frame().reverse.exit_phase, ReverseExitPhase::Idle);

    assert_oneshot_veil_and_stray_rotary();
}

#[test]
fn wave25b_prewake_redundant_sleep_preserves_boot_veil_while_crank_dip_stays_oneshot() {
    let dt = 1.0 / 60.0;

    // 1. Cold Door-Open Stealth Pre-Wake (CarPlay NOT yet live) + redundant `WakeSleep(false)`
    //    MUST preserve `boot_veil_armed_for_wake = true` & `boot_veil_consumed = false`, so ACC ON
    //    wakes directly into Sculpted Mazda Crest Boot Veil with ZERO Home screen reveal!
    let mut eng_veil = KodoEngine::new_live();
    eng_veil.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    eng_veil.enter_cold_stealth_sleep();
    eng_veil.arm_boot_veil_for_wake();
    assert!(!eng_veil.frame().awake);
    assert!(eng_veil.boot_veil.is_armed_for_wake());
    assert!(!eng_veil.boot_veil.is_consumed());

    // Redundant `false -> false` sleep ticks during Pre-Wake:
    eng_veil.handle_input(KodoInput::WakeSleep { awake: false }, 0.5);
    eng_veil.handle_input(KodoInput::WakeSleep { awake: false }, 1.0);
    let _ = step_frames(&mut eng_veil, 10, dt, 1.0);
    assert!(!eng_veil.frame().awake);
    assert_eq!(eng_veil.frame().wake, 0.0);
    assert!(
        eng_veil.boot_veil.is_armed_for_wake(),
        "redundant Pre-Wake set_awake(false) MUST NOT disarm BootVeilState::ArmedForWake"
    );
    assert!(
        !eng_veil.boot_veil.is_consumed(),
        "redundant Pre-Wake set_awake(false) MUST NOT prematurely consume BootVeilState"
    );

    // ACC ON (`false -> true`): arms Boot Veil immediately (zero Home flash!) and consumes one-shot.
    eng_veil.handle_input(KodoInput::WakeSleep { awake: true }, 5.42);
    assert!(eng_veil.frame().awake);
    assert_eq!(eng_veil.boot_veil_phase(), BootVeilPhase::Active);
    assert!(eng_veil.boot_veil.is_consumed());
    assert!(!eng_veil.boot_veil.is_armed_for_wake());

    // Real `Awake -> Dark -> Awake` crank dip MUST cancel Boot Veil and NEVER replay it!
    eng_veil.handle_input(KodoInput::WakeSleep { awake: false }, 5.60);
    assert_eq!(eng_veil.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(eng_veil.boot_veil.is_consumed());
    eng_veil.arm_boot_veil_for_wake(); // one-shot latch blocks re-arming
    assert!(!eng_veil.boot_veil.is_armed_for_wake());
    eng_veil.handle_input(KodoInput::WakeSleep { awake: true }, 5.80);
    assert_eq!(
        eng_veil.boot_veil_phase(),
        BootVeilPhase::Inactive,
        "crank-dip Awake -> Dark -> Awake must never replay Boot Veil"
    );

    // 2. Cold Door-Open Stealth Pre-Wake + redundant `WakeSleep(false)` + CarPlay connects in the
    //    dark -> ACC ON wakes straight into `Screen::CarPlay` from obsidian (zero Home flash!).
    let mut eng_cp = KodoEngine::new_live();
    eng_cp.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    eng_cp.enter_cold_stealth_sleep();
    eng_cp.arm_boot_veil_for_wake();
    eng_cp.handle_input(KodoInput::WakeSleep { awake: false }, 0.5);
    eng_cp.handle_input(KodoInput::CarPlayConnected(true), 4.0);
    eng_cp.handle_input(KodoInput::CarPlayVideoReady(true), 4.2);
    eng_cp.handle_input(KodoInput::WakeSleep { awake: false }, 4.5);
    eng_cp.handle_input(KodoInput::WakeSleep { awake: true }, 5.42);
    assert!(eng_cp.frame().awake);
    assert_eq!(eng_cp.frame().screen, Screen::CarPlay);
    assert_eq!(eng_cp.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(eng_cp.frame().carplay.enter_from_boot_veil);
    assert_eq!(eng_cp.frame().screen_w[0], 0.0);
    assert_eq!(eng_cp.frame().carplay.enter_plane_alpha, 0.0);
}

#[test]
fn go_screen_carplay_preserves_active_boot_veil_direct_dissolve_and_other_screens_still_disarm() {
    // 1. Active BootVeil + `clear_pending_carplay_foreground()` + `KodoInput::GoScreen(CarPlay)`
    //    (exact `GuestSubsystems` handoff sequence) MUST transition directly `Active ->
    //    ExitingToCarPlay` without prematurely converting BootVeil to `ExitingToHome`.
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(eng.try_arm_boot_veil());
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Active);
    assert!(eng.frame().boot_auto_launch_armed);

    eng.arm_pending_carplay_foreground();
    eng.clear_pending_carplay_foreground();
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);

    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng.boot_veil_phase(),
        BootVeilPhase::ExitingToCarPlay,
        "GoScreen(CarPlay) must preserve direct BootVeil -> ExitingToCarPlay obsidian dissolve"
    );
    assert!(eng.frame().carplay.enter_from_boot_veil);
    assert_eq!(eng.frame().carplay.enter_start_bg_vis, 0.0);
    assert!(!eng.frame().boot_auto_launch_armed);

    // 2. When BootVeil is Inactive (e.g. zero-phone boot) with `boot_auto_launch_armed == true`,
    //    `GoScreen(CarPlay)` still disarms `boot_auto_launch_armed` cleanly.
    let mut eng_inactive = KodoEngine::new_live();
    assert_eq!(eng_inactive.boot_veil_phase(), BootVeilPhase::Inactive);
    assert!(eng_inactive.frame().boot_auto_launch_armed);
    eng_inactive.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
    assert_eq!(eng_inactive.frame().screen, Screen::CarPlay);
    assert!(!eng_inactive.frame().boot_auto_launch_armed);
    assert!(!eng_inactive.frame().carplay.enter_from_boot_veil);

    // 3. Non-Home, non-CarPlay `GoScreen(scr)` from active BootVeil MUST still disarm and exit
    //    BootVeil cleanly (`ExitingToHome`).
    for scr in [
        Screen::Settings,
        Screen::Vehicle,
        Screen::Fm,
        Screen::Maps,
        Screen::CarPlayStandby,
    ] {
        let mut e = KodoEngine::new_live();
        e.set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
        assert!(e.try_arm_boot_veil());
        assert_eq!(e.boot_veil_phase(), BootVeilPhase::Active);
        e.handle_input(KodoInput::GoScreen(scr), 1.0);
        assert_eq!(e.frame().screen, scr);
        assert_eq!(
            e.boot_veil_phase(),
            BootVeilPhase::ExitingToHome,
            "GoScreen({scr:?}) must still disarm BootVeil cleanly"
        );
        assert!(!e.frame().boot_auto_launch_armed);
    }

    // 4. Active BootVeil -> software `GoScreen(Reverse)` -> `GoScreen(CarPlay)` MUST cancel
    //    BootVeil cleanly (`Inactive`) rather than stranding `BootVeilPhase::Active` over CarPlay.
    let mut eng_rev = KodoEngine::new_live();
    eng_rev.set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(eng_rev.try_arm_boot_veil());
    assert_eq!(eng_rev.boot_veil_phase(), BootVeilPhase::Active);
    eng_rev.handle_input(KodoInput::GoScreen(Screen::Reverse), 1.0);
    assert_eq!(eng_rev.frame().screen, Screen::Reverse);
    assert_eq!(eng_rev.boot_veil_phase(), BootVeilPhase::Active);
    eng_rev.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.1);
    assert_eq!(eng_rev.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng_rev.boot_veil_phase(),
        BootVeilPhase::Inactive,
        "GoScreen(CarPlay) from software Reverse must clear active BootVeil cleanly"
    );
    assert!(!eng_rev.frame().carplay.enter_from_boot_veil);
    assert!(!eng_rev.frame().boot_auto_launch_armed);
}

#[test]
fn screen_off_curtain_timing_midpoint_reversal_reverse_bypass_and_no_warning_wipe() {
    use mzd_protocol::{VehicleWarningsEvent, WARN_LOW_FUEL, WARN_SRC_0143};

    let dt = 1.0 / 60.0;
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 45, dt, 0.0);
    assert!(eng.frame().awake);
    assert_eq!(eng.frame().screen_curtain, 0.0);

    // Seed an active warning — manual Screen Off MUST NOT wipe warnings or emit RequestDeepSleep.
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0143,
            warning_bits_lo: WARN_LOW_FUEL,
            ..Default::default()
        }),
        t,
    );
    assert_eq!(eng.frame().warnings.count(), 1);
    let _ = eng.drain_actions().count();

    // 1. ScreenOffChanged(true): smooth 340 ms close (0.0 -> 1.0), stays awake, zero DeepSleep.
    eng.handle_input(KodoInput::ScreenOffChanged { off: true }, t);
    t = step_frames(&mut eng, 10, dt, t);
    let mid_close = eng.frame().screen_curtain;
    assert!(
        mid_close > 0.15 && mid_close < 0.85,
        "mid_close={mid_close}"
    );
    assert!(eng.frame().awake);

    // Complete 340 ms close (~11 more frames).
    t = step_frames(&mut eng, 12, dt, t);
    assert!((eng.frame().screen_curtain - 1.0).abs() < 1e-4);
    assert!(eng.frame().awake);
    assert_eq!(eng.frame().warnings.count(), 1);
    assert!(
        eng.drain_actions()
            .all(|a| !matches!(a, KodoAction::RequestDeepSleep))
    );

    // 2. FMVSS 111: engaging Reverse bypasses screen_curtain to 0.0 at 0 ms!
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().screen_curtain, 0.0);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.02);

    // 3. ScreenOffChanged(false): smooth 300 ms open (1.0 -> 0.0) with midpoint reversal continuity.
    eng.handle_input(KodoInput::ScreenOffChanged { off: false }, t + 0.04);
    t = step_frames(&mut eng, 6, dt, t + 0.04);
    let mid_open = eng.frame().screen_curtain;
    assert!(mid_open > 0.05 && mid_open < 0.90, "mid_open={mid_open}");

    // Reverse back to closing mid-flight: no jump/discontinuity.
    eng.handle_input(KodoInput::ScreenOffChanged { off: true }, t);
    assert!((eng.frame().screen_curtain - mid_open).abs() < 1e-4);
    eng.handle_input(KodoInput::ScreenOffChanged { off: false }, t + 0.01);
    t = step_frames(&mut eng, 20, dt, t + 0.01);
    assert_eq!(eng.frame().screen_curtain, 0.0);
    let _ = t;
}

#[test]
fn boot_veil_active_handoff_grace_holds_to_13s_cap_and_dissolves_on_handoff_drop() {
    let dt = 1.0 / 60.0;

    // 1. Phone absent (idle paired phone): dissolves cleanly at 8.0 s (BOOT_VEIL_TIMEOUT_SECS).
    let mut absent = live_engine_with_cached_phone();
    assert!(absent.try_arm_boot_veil());
    let t_abs = step_frames(&mut absent, 474, dt, 0.0); // 7.90 s
    assert_eq!(absent.boot_veil_phase(), BootVeilPhase::Active);
    let _ = step_frames(&mut absent, 10, dt, t_abs); // 8.07 s
    assert_eq!(absent.boot_veil_phase(), BootVeilPhase::ExitingToHome);

    // 2. Active BT ACL -> Wi-Fi handoff holds past 8.0 s and dissolves at 13.0 s hard ceiling.
    let mut grace = KodoEngine::new_live();
    grace.set_paired_devices_with_macs(
        &[PairedDeviceUi::new("Alexander's iPhone", true, false)],
        &[StackStr::from_str_trunc("E4:53:00:00:00:17")],
    );
    assert!(grace.try_arm_boot_veil());
    let mut t = step_frames(&mut grace, 180, dt, 0.0); // 3.0 s with BT ACL connected
    // iOS drops BT ACL to join Wi-Fi CarPlay -> arms 10 s connecting_hold (active through 13.0 s).
    grace.set_paired_devices_with_macs(
        &[PairedDeviceUi::new("Alexander's iPhone", false, false)],
        &[StackStr::from_str_trunc("E4:53:00:00:00:17")],
    );
    t = step_frames(&mut grace, 360, dt, t); // 9.0 s (> 8.0 s, < 13.0 s)
    assert_eq!(grace.boot_veil_phase(), BootVeilPhase::Active);
    t = step_frames(&mut grace, 210, dt, t); // 12.5 s (< 13.0 s)
    assert_eq!(grace.boot_veil_phase(), BootVeilPhase::Active);
    let _ = step_frames(&mut grace, 36, dt, t); // 13.1 s (> 13.0 s cap)
    assert_eq!(grace.boot_veil_phase(), BootVeilPhase::ExitingToHome);

    // 3. Late wireless CarPlay attach at 9.5 s sweeps straight into CarPlay with zero Home flash.
    let mut late_cp = KodoEngine::new_live();
    late_cp.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", true, false)]);
    assert!(late_cp.try_arm_boot_veil());
    let t_cp = step_frames(&mut late_cp, 570, dt, 0.0); // 9.5 s
    assert_eq!(late_cp.boot_veil_phase(), BootVeilPhase::Active);
    late_cp.handle_input(KodoInput::CarPlayConnected(true), t_cp);
    late_cp.handle_input(KodoInput::CarPlayVideoReady(true), t_cp + 0.05);
    assert_eq!(late_cp.frame().screen, Screen::CarPlay);
    assert_eq!(late_cp.boot_veil_phase(), BootVeilPhase::ExitingToCarPlay);
    assert_eq!(late_cp.frame().carplay.enter_plane_alpha, 0.0);

    // 4. Handoff stopping after >= 8.0 s dissolves Boot Veil immediately on that frame.
    let mut dropped = KodoEngine::new_live();
    dropped.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", false, true)]);
    assert!(dropped.try_arm_boot_veil());
    let t_drop = step_frames(&mut dropped, 540, dt, 0.0); // 9.0 s (> 8.0 s)
    assert_eq!(dropped.boot_veil_phase(), BootVeilPhase::Active);
    dropped.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", false, false)]);
    dropped.step(dt, t_drop + dt as f64);
    assert_eq!(dropped.boot_veil_phase(), BootVeilPhase::ExitingToHome);
}

#[test]
fn boot_veil_grace_respects_immediate_user_input_and_reverse_exit_contract() {
    let dt = 1.0 / 60.0;

    // 1. Touch, Commander rotate, and HardKey during 8..13 s grace still dismiss immediately (0 ms).
    for dismiss_input in [
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 240.0,
        },
        KodoInput::CommanderRotate(2),
        KodoInput::KeyPress(HardKey::Music),
    ] {
        let mut eng = KodoEngine::new_live();
        eng.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", true, false)]);
        assert!(eng.try_arm_boot_veil());
        let t = step_frames(&mut eng, 570, dt, 0.0); // 9.5 s inside active-handoff grace
        assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Active);
        eng.handle_input(dismiss_input, t);
        assert_eq!(eng.boot_veil_phase(), BootVeilPhase::ExitingToHome);
    }

    // 2. Reverse entered at 9.0 s during active handoff:
    //    - Exiting while handoff is still active (9.0 < 13.0) keeps Boot Veil Active.
    let mut rev_keep = KodoEngine::new_live();
    rev_keep.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", true, false)]);
    assert!(rev_keep.try_arm_boot_veil());
    let mut t_rk = step_frames(&mut rev_keep, 540, dt, 0.0); // 9.0 s
    assert_eq!(rev_keep.boot_veil_phase(), BootVeilPhase::Active);
    rev_keep.handle_input(KodoInput::ReverseChanged { engaged: true }, t_rk);
    t_rk = step_frames(&mut rev_keep, 60, dt, t_rk); // paused at 9.0 s
    rev_keep.handle_input(KodoInput::ReverseChanged { engaged: false }, t_rk);
    assert_eq!(rev_keep.frame().screen, Screen::Home);
    assert_eq!(rev_keep.boot_veil_phase(), BootVeilPhase::Active);

    //    - Exiting after handoff dropped during Reverse (9.0 >= 8.0, !active_handoff) cancels Veil.
    let mut rev_drop = KodoEngine::new_live();
    rev_drop.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", false, true)]);
    assert!(rev_drop.try_arm_boot_veil());
    let mut t_rd = step_frames(&mut rev_drop, 540, dt, 0.0); // 9.0 s
    rev_drop.handle_input(KodoInput::ReverseChanged { engaged: true }, t_rd);
    t_rd = step_frames(&mut rev_drop, 30, dt, t_rd);
    rev_drop.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", false, false)]);
    rev_drop.handle_input(KodoInput::ReverseChanged { engaged: false }, t_rd);
    assert_eq!(rev_drop.frame().screen, Screen::Home);
    assert_eq!(rev_drop.boot_veil_phase(), BootVeilPhase::Inactive);
}

#[test]
fn issue_117_reverse_exit_snaps_cam_z_for_carplay_and_smoothly_defocuses_holding_carplay() {
    let dt = 1.0 / 60.0;

    // 1. BootVeil/Home -> Reverse -> CarPlay (`prev_screen != Screen::CarPlay`):
    //    `cam_z` and `cam_vel` MUST snap to 0.0 immediately so settled CarPlay never spends
    //    ~950 ms trapped in `frame_in_transition()` waiting for an invisible native spring.
    let mut eng = live_engine_with_cached_phone();
    assert!(eng.try_arm_boot_veil());
    let mut t = step_frames(&mut eng, 60, dt, 0.0);
    assert!(
        eng.frame().cam_z > 0.5,
        "precondition: Home/BootVeil cam_z should start near 1.0, got {}",
        eng.frame().cam_z
    );
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        t,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    t = step_frames(&mut eng, 16, dt, t);
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(eng.frame().cam_z, 0.0);
    assert_eq!(eng.frame().cam_vel, 0.0);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    for _ in 0..20 {
        t += dt as f64;
        eng.step(dt, t);
        assert!(
            eng.frame().cam_vel.abs() < 1e-4,
            "Reverse -> CarPlay exit must keep cam_vel settled at 0.0, got {}",
            eng.frame().cam_vel
        );
    }
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);

    // 2. CarPlay -> Reverse -> CarPlay (`video_ready = false` -> `HoldingCarPlay`):
    //    `exit_progress` starts at 0.0, ramps smoothly across `REVERSE_EXIT_HOLD_BLUR_SECS`
    //    (120 ms cubic S-curve, no 1-frame snap to 1.0), holds 1.0, then transitions cleanly
    //    into `UnblurringCarPlay` when iOS's fresh IDR binds.
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    t = step_frames(&mut eng, 16, dt, t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::HoldingCarPlay
    );
    assert_eq!(eng.frame().reverse.exit_progress, 0.0);

    let mut prev = 0.0f32;
    let mut saw_mid = false;
    for i in 1..=8 {
        t += dt as f64;
        eng.step(dt, t);
        assert_eq!(
            eng.frame().reverse.exit_phase,
            ReverseExitPhase::HoldingCarPlay
        );
        let p = eng.frame().reverse.exit_progress;
        if i == 1 {
            assert!(
                p > 0.0 && p < 0.05,
                "Frame 1 of HoldingCarPlay must ease softly out of sharp camera, got {p}"
            );
        }
        assert!(
            p >= prev,
            "HoldingCarPlay defocus progress must be monotonic: prev={prev} cur={p}"
        );
        if p > 0.15 && p < 0.90 {
            saw_mid = true;
        }
        prev = p;
    }
    assert!(
        saw_mid,
        "HoldingCarPlay must pass smoothly through mid-defocus"
    );
    assert!(
        (eng.frame().reverse.exit_progress - 1.0).abs() < 1e-4,
        "HoldingCarPlay must reach full blur (1.0) by 133 ms (> 120 ms), got {}",
        eng.frame().reverse.exit_progress
    );

    // Fresh IDR arrives -> single seamless 240 ms UnblurringCarPlay -> Idle.
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    let _ = step_frames(&mut eng, 18, dt, t);
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!(eng.frame().carplay.unblur >= 0.999);
}
